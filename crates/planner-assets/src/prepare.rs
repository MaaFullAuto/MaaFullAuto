use crate::{Result, check, get, invalid, safe, sha256};
use md5::{Digest, Md5};
use planner_runtime::cancellation::Cancellation;
use planner_runtime::http::Client;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::Read,
    path::{Path, PathBuf},
    time::Duration,
};
pub const EXPORTER_URL: &str = "https://github.com/aelurum/AssetStudioMod/releases/download/ak-v1.2.1/ArknightsStudioCLI-net8-Portable.v1.2.1.zip";
pub const EXPORTER_BUNDLE: &str =
    "tools/arknights-studio/ArknightsStudioCLI-net8-Portable.v1.2.1.zip";
pub const EXPORTER_SHA256: &str =
    "ee3fa9f3c616560276a5f49f8d50878d6ea413fdb9ac325e298cf98f58a718b8";
const NETWORK: &str = "https://ak-conf.hypergryph.com/config/prod/official/network_config";
const OPTIONS: &[&str] = &[
    "-g",
    "containerFull",
    "-t",
    "Sprite,AkPortraitSprite",
    "--log-level",
    "info",
];
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Options {
    pub activity_id: String,
    pub bundles: Vec<String>,
    pub resolve_dependencies: bool,
    pub max_bundle_bytes: u64,
    pub max_output_bytes: u64,
    pub export_timeout_secs: u64,
}
impl Options {
    pub fn validate(&self) -> Result<()> {
        if self.activity_id.is_empty()
            || self.activity_id.len() > 120
            || !self
                .activity_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
            || !(1..=100).contains(&self.bundles.len())
            || !(1..=1024 * 1024 * 1024).contains(&self.max_bundle_bytes)
            || !(1..=1024 * 1024 * 1024).contains(&self.max_output_bytes)
            || !(1..=3600).contains(&self.export_timeout_secs)
        {
            return Err(invalid("invalid explicit assets options"));
        }
        let mut seen = BTreeSet::new();
        for name in &self.bundles {
            safe::relative(name)?;
            if name.len() > 512 || !seen.insert(safe::key(name)) {
                return Err(invalid("duplicate/oversize bundle name"));
            }
        }
        Ok(())
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Asset {
    pub id: String,
    pub path: String,
    pub sha256: String,
    pub size: u64,
    pub width: u32,
    pub height: u32,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Manifest {
    pub source: Value,
    pub assets: Vec<Asset>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Prepared {
    pub status: String,
    pub identity: String,
    pub snapshot: PathBuf,
    pub reused: bool,
    pub asset_count: usize,
    pub res_version: String,
    pub client_version: String,
    pub dependency_scope: String,
}
/// Hold for the entire consumer operation; cleanup must obtain exclusive pin ownership.
pub struct SnapshotPin {
    pub prepared: Prepared,
    pub manifest: Manifest,
    _pin: File,
    _cache: File,
}
impl SnapshotPin {
    pub fn read(&self, id: &str) -> Result<Vec<u8>> {
        let a = self
            .manifest
            .assets
            .iter()
            .find(|a| a.id == id)
            .ok_or_else(|| invalid("unknown exported asset"))?;
        read_asset(&self.prepared.snapshot, a)
    }
}
#[allow(clippy::too_many_arguments)]
pub trait Exporter: Send + Sync {
    /// Trusted fixture seam; native production always verifies the fixed archive.
    fn prepare_tool(
        &self,
        client: &dyn Client,
        root: &Path,
        cancel: &Cancellation,
    ) -> Result<PathBuf> {
        let _ = client; // Tool preparation never downloads executable code.
        let executable = std::env::current_exe()?;
        exporter_at(
            executable
                .parent()
                .ok_or_else(|| invalid("executable directory missing"))?,
            root,
            cancel,
        )
    }
    fn export(
        &self,
        dll: &Path,
        input: &Path,
        output: &Path,
        job: &Path,
        timeout: Duration,
        max_output: u64,
        cancel: &Cancellation,
    ) -> Result<()>;
}
pub struct NativeExporter;
impl Exporter for NativeExporter {
    fn export(
        &self,
        dll: &Path,
        input: &Path,
        output: &Path,
        job: &Path,
        timeout: Duration,
        max_output: u64,
        cancel: &Cancellation,
    ) -> Result<()> {
        export_process(
            Path::new("dotnet.exe"),
            dll,
            input,
            output,
            job,
            timeout,
            max_output,
            cancel,
        )
    }
}
/// Execute the pinned exporter with an explicit .NET host; supports native process fixtures.
#[allow(clippy::too_many_arguments)]
pub fn export_process(
    dotnet: &Path,
    dll: &Path,
    input: &Path,
    output: &Path,
    job: &Path,
    timeout: Duration,
    max_output: u64,
    cancel: &Cancellation,
) -> Result<()> {
    #[cfg(not(windows))]
    {
        let _ = (dotnet, dll, input, output, job, timeout, max_output, cancel);
        Err(invalid(
            "production AssetStudio exporter requires Windows x64",
        ))
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use std::process::{Command, Stdio};
        check(cancel)?;
        fs::create_dir_all(output)?;
        use planner_runtime::process::{DirectoryChanges, wait_handles};
        use std::os::windows::io::AsRawHandle;
        let changes = DirectoryChanges::watch(job, true, true)?;
        let cancel_event = cancel.event()?;
        let log = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(job.join("export.log"))?;
        let mut child = Command::new(dotnet)
            .arg(dll)
            .arg(input)
            .args(OPTIONS)
            .arg("-o")
            .arg(output)
            .env("DOTNET_ROLL_FORWARD", "Major")
            .current_dir(job)
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log)
            .creation_flags(0x08000000)
            .spawn()?;
        let job_guard = match planner_runtime::process::ProcessJob::assign(&child) {
            Ok(v) => v,
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e.into());
            }
        };
        let deadline = std::time::Instant::now() + timeout;
        let result = (|| {
            loop {
                check(cancel)?;
                if std::time::Instant::now() >= deadline {
                    return Err(invalid("AssetStudio export timeout"));
                }
                safe::files(output, max_output, 100000)?;
                if fs::metadata(job.join("export.log"))?.len() > 16 * 1024 * 1024 {
                    return Err(invalid("export log budget"));
                }
                let handles = [
                    child.as_raw_handle(),
                    cancel_event.handle(),
                    changes.handle(),
                ];
                match wait_handles(
                    &handles,
                    Some(deadline.saturating_duration_since(std::time::Instant::now())),
                )? {
                    Some(0) => {
                        let status = child.wait()?;
                        if !status.success() {
                            return Err(invalid(format!("AssetStudio exit {status}")));
                        }
                        // A file may have been published concurrently with process exit.
                        safe::files(output, max_output, 100000)?;
                        if fs::metadata(job.join("export.log"))?.len() > 16 * 1024 * 1024 {
                            return Err(invalid("export log budget"));
                        }
                        return Ok(());
                    }
                    Some(1) => return Err(planner_runtime::Error::Cancelled.into()),
                    Some(_) => changes.rearm()?,
                    None => return Err(invalid("AssetStudio export timeout")),
                }
            }
        })();
        drop(job_guard);
        let _ = child.wait();
        result
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Entry {
    name: String,
    total_size: u64,
    ab_size: u64,
    md5: String,
    #[serde(default)]
    cat: Option<u64>,
    #[serde(default)]
    meta: Option<u64>,
    #[serde(default)]
    hash: Option<String>,
}
pub struct Source {
    client: String,
    resource: String,
    base: String,
    entries: BTreeMap<String, Entry>,
    hashes: BTreeMap<String, String>,
    raw: BTreeMap<String, Vec<u8>>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceInspection {
    pub client_version: String,
    pub res_version: String,
    pub bundle_count: usize,
    pub source_hashes: BTreeMap<String, String>,
}
/// Bounded public metadata observation using the production parser. No APK,
/// bundle, account, exporter or game interaction is performed.
pub fn inspect_source(client: &dyn Client, cancel: &Cancellation) -> Result<SourceInspection> {
    let source = source(client, cancel)?;
    Ok(SourceInspection {
        client_version: source.client,
        res_version: source.resource,
        bundle_count: source.entries.len(),
        source_hashes: source.hashes,
    })
}
fn official(url: &str, host: &str) -> Result<()> {
    let u = url::Url::parse(url).map_err(|_| invalid("invalid official URL"))?;
    if u.scheme() != "https"
        || u.host_str() != Some(host)
        || !u.username().is_empty()
        || u.password().is_some()
        || u.fragment().is_some()
        || u.port().is_some_and(|p| p != 443)
    {
        return Err(invalid("asset URL left official host"));
    }
    Ok(())
}
fn version(value: &Value, name: &str) -> Result<String> {
    let v = value[name]
        .as_str()
        .ok_or_else(|| invalid("missing resource version"))?;
    if v.is_empty()
        || v.len() > 121
        || !v
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        || !v.as_bytes()[0].is_ascii_alphanumeric()
    {
        return Err(invalid("resource version format"));
    }
    Ok(v.into())
}
pub fn source(client: &dyn Client, cancel: &Cancellation) -> Result<Source> {
    let network_raw = get(client, NETWORK, 1024 * 1024, cancel, true)?;
    let wrapper: Value = serde_json::from_slice(&network_raw)?;
    let network: Value = serde_json::from_str(
        wrapper["content"]
            .as_str()
            .ok_or_else(|| invalid("network content"))?,
    )?;
    let key = network["funcVer"]
        .as_str()
        .map(str::to_owned)
        .or_else(|| network["funcVer"].as_u64().map(|v| v.to_string()))
        .ok_or_else(|| invalid("network funcVer"))?;
    let urls = &network["configs"][key]["network"];
    let hv = urls["hv"]
        .as_str()
        .ok_or_else(|| invalid("missing version URL"))?
        .replace("{0}", "Android");
    official(&hv, "ak-conf.hypergryph.com")?;
    let version_raw = get(client, &hv, 1024 * 1024, cancel, true)?;
    let versions: Value = serde_json::from_slice(&version_raw)?;
    let resource = version(&versions, "resVersion")?;
    let cv = version(&versions, "clientVersion")?;
    let base = format!(
        "{}/Android/assets/{resource}/",
        urls["hu"]
            .as_str()
            .ok_or_else(|| invalid("missing hot update URL"))?
            .trim_end_matches('/')
    );
    official(&base, "ak.hycdn.cn")?;
    let manifest_raw = get(
        client,
        &format!("{base}hot_update_list.json"),
        8 * 1024 * 1024,
        cancel,
        true,
    )?;
    let manifest: Value = serde_json::from_slice(&manifest_raw)?;
    if manifest["versionId"].as_str() != Some(&resource) {
        return Err(invalid("hot-update version differs from resource version"));
    }
    let entries = manifest["abInfos"]
        .as_array()
        .ok_or_else(|| invalid("manifest entries"))?;
    if entries.len() > 100000 {
        return Err(invalid("manifest entry budget"));
    }
    let mut map = BTreeMap::new();
    let mut seen = BTreeSet::new();
    for entry in entries {
        let entry: Entry = serde_json::from_value(entry.clone())?;
        safe::relative(&entry.name)?;
        if entry.name.len() > 512 || !seen.insert(safe::key(&entry.name)) {
            return Err(invalid("duplicate manifest bundle"));
        }
        map.insert(entry.name.clone(), entry);
    }
    let raw: BTreeMap<String, Vec<u8>> = BTreeMap::from([
        ("network".into(), network_raw),
        ("version".into(), version_raw),
        ("manifest".into(), manifest_raw),
    ]);
    let hashes = raw.iter().map(|(k, v)| (k.clone(), sha256(v))).collect();
    Ok(Source {
        client: cv,
        resource,
        base,
        entries: map,
        hashes,
        raw,
    })
}
impl Source {
    pub fn hashes(&self) -> &BTreeMap<String, String> {
        &self.hashes
    }
}
fn md5(data: &[u8]) -> String {
    hex::encode(Md5::digest(data))
}
fn bundle(
    client: &dyn Client,
    root: &Path,
    source: &Source,
    entry: &Entry,
    remaining: u64,
    cancel: &Cancellation,
) -> Result<(Vec<u8>, Value)> {
    if entry.total_size == 0
        || entry.ab_size == 0
        || entry.total_size > remaining
        || entry.ab_size > remaining
    {
        return Err(invalid("bundle size exceeds budget"));
    }
    let full = entry.md5.len() == 32 && entry.md5.bytes().all(|b| b.is_ascii_hexdigit());
    let anon = entry
        .name
        .strip_prefix("anon/")
        .and_then(|v| v.strip_suffix(".bin"))
        .is_some_and(|v| {
            v.len() == 32
                && v.bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        });
    let opaque = anon
        && entry.md5.len() == 4
        && entry
            .md5
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        && entry.cat == Some(1)
        && entry.meta == Some(1)
        && entry.hash.as_deref() == Some(&entry.md5);
    if !full && !opaque {
        return Err(invalid("unsupported bundle checksum"));
    }
    let key = if full {
        entry.md5.to_lowercase()
    } else {
        sha256(&serde_json::to_vec(&json!([
            source.hashes["manifest"],
            entry.name,
            entry.md5
        ]))?)
    };
    let folder = root.join("bundles");
    fs::create_dir_all(&folder)?;
    let path = folder.join(format!("{key}.ab"));
    let evidence = folder.join(format!("{key}.json"));
    safe::no_links(&path)?;
    safe::no_links(&evidence)?;
    let bytes = if path.exists() {
        if path.metadata()?.len() != entry.ab_size || evidence.metadata()?.len() > 1024 {
            return Err(invalid("bundle cache size"));
        }
        let bytes = fs::read(&path)?;
        let hash: String = serde_json::from_slice(&fs::read(&evidence)?)?;
        if sha256(&bytes) != hash {
            return Err(invalid("bundle cache SHA256 mismatch"));
        }
        bytes
    } else {
        let encoded = entry.name.replace('/', "_").replace('#', "__");
        let encoded = encoded
            .rsplit_once('.')
            .map(|(base, _)| format!("{base}.dat"))
            .ok_or_else(|| invalid("bundle extension"))?;
        let encoded = url::form_urlencoded::byte_serialize(encoded.as_bytes())
            .collect::<String>()
            .replace('+', "%20");
        let container = get(
            client,
            &format!("{}{encoded}", source.base),
            entry.total_size,
            cancel,
            true,
        )?;
        if container.len() as u64 != entry.total_size {
            return Err(invalid("bundle container length"));
        }
        safe::member(&container, &entry.name, entry.ab_size)?
    };
    if bytes.len() as u64 != entry.ab_size || (full && md5(&bytes) != entry.md5.to_lowercase()) {
        return Err(invalid("bundle MD5/length mismatch"));
    }
    if !path.exists() {
        if evidence.exists() {
            if evidence.metadata()?.len() > 1024
                || serde_json::from_slice::<String>(&fs::read(&evidence)?)? != sha256(&bytes)
            {
                return Err(invalid("bundle cached evidence mismatch"));
            }
        } else {
            safe::write(&evidence, &serde_json::to_vec(&sha256(&bytes))?)?;
        }
        safe::write(&path, &bytes)?;
    }
    Ok((
        bytes,
        json!({"source":"hot_update","manifest_sha256":source.hashes["manifest"],"checksum_kind":if full{"md5"}else{"opaque_revision_zip_crc"},"checksum":entry.md5}),
    ))
}
fn exporter_at(installation: &Path, root: &Path, cancel: &Cancellation) -> Result<PathBuf> {
    check(cancel)?;
    let path = installation.join(EXPORTER_BUNDLE);
    safe::no_links(&path)?;
    if !path.is_file() {
        return Err(invalid(
            "bundled ArknightsStudioCLI missing; repair the installation",
        ));
    }
    if path.metadata()?.len() > 256 * 1024 * 1024 {
        return Err(invalid("exporter archive too large"));
    }
    let bytes = fs::read(&path)?;
    if sha256(&bytes) != EXPORTER_SHA256 {
        return Err(invalid("bundled AssetStudio SHA256 mismatch"));
    }
    check(cancel)?;
    let parent = root.join("exporters");
    fs::create_dir_all(&parent)?;
    let temp = tempfile::Builder::new()
        .prefix(".exporter-")
        .tempdir_in(&parent)?;
    let files = safe::extract(&bytes, temp.path(), 512 * 1024 * 1024)?;
    let destination = parent.join(EXPORTER_SHA256);
    if destination.exists() {
        let actual = safe::files(&destination, 512 * 1024 * 1024, 10000)?;
        if actual.len() != files.len() {
            return Err(invalid("exporter cached files changed"));
        }
        for (name, hash) in &files {
            safe::no_links(&destination.join(name))?;
            if sha256(&fs::read(destination.join(name))?) != *hash {
                return Err(invalid("exporter executable/dependency changed"));
            }
        }
    } else {
        fs::rename(temp.path(), &destination)?;
    }
    let dlls = files
        .iter()
        .filter(|(name, _)| name.rsplit('/').next() == Some("ArknightsStudioCLI.dll"))
        .collect::<Vec<_>>();
    if dlls.len() != 1 {
        return Err(invalid("exporter DLL missing/ambiguous"));
    }
    Ok(destination.join(&dlls[0].0))
}
fn read_asset(snapshot: &Path, asset: &Asset) -> Result<Vec<u8>> {
    safe::relative(&asset.path)?;
    let path = snapshot.join(&asset.path);
    safe::no_links(&path)?;
    if path.metadata()?.len() != asset.size || asset.size > 64 * 1024 * 1024 {
        return Err(invalid("asset size changed"));
    }
    let bytes = fs::read(path)?;
    if sha256(&bytes) != asset.sha256 {
        return Err(invalid("asset hash changed"));
    }
    decode(&bytes)?;
    Ok(bytes)
}
pub(crate) fn decode(bytes: &[u8]) -> Result<image::RgbaImage> {
    use image::ImageReader;
    let mut reader = ImageReader::with_format(std::io::Cursor::new(bytes), image::ImageFormat::Png);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    limits.max_alloc = Some(64 * 1024 * 1024);
    reader.limits(limits);
    let image = reader.decode()?;
    if image.width() == 0
        || image.height() == 0
        || image.width() as u64 * image.height() as u64 > 4194304
    {
        return Err(invalid("PNG dimensions budget"));
    }
    Ok(image.to_rgba8())
}
pub fn prepare(
    client: &dyn Client,
    export: &dyn Exporter,
    cache: &Path,
    options: &Options,
    cancel: &Cancellation,
) -> Result<SnapshotPin> {
    prepare_with_alternate(client, export, cache, options, None, cancel)
}

/// Activity UI families may share art. Resolve the alternate root in the same
/// pinned index as the instance bundle, before traversing its dependencies.
pub fn prepare_with_alternate(
    client: &dyn Client,
    export: &dyn Exporter,
    cache: &Path,
    options: &Options,
    alternate_root: Option<&str>,
    cancel: &Cancellation,
) -> Result<SnapshotPin> {
    options.validate()?;
    let source = source(client, cancel)?;
    prepare_from_source(
        client,
        export,
        cache,
        options,
        alternate_root,
        &source,
        cancel,
    )
}

pub fn prepare_from_source(
    client: &dyn Client,
    export: &dyn Exporter,
    cache: &Path,
    options: &Options,
    alternate_root: Option<&str>,
    source: &Source,
    cancel: &Cancellation,
) -> Result<SnapshotPin> {
    options.validate()?;
    check(cancel)?;
    let root = std::path::absolute(cache.join("activity-assets"))?;
    let cache_lock = safe::shared_lock(&root)?;
    let _publish_lock = safe::named_lock(&root, ".publish.lock", false)?;
    let _group_locks = [
        "bundles",
        "indices",
        "exporter-archives",
        "exporters",
        "exports",
        "jobs",
    ]
    .into_iter()
    .map(|name| safe::shared_lock(&root.join(name)))
    .collect::<Result<Vec<_>>>()?;
    let metadata = root.join("metadata");
    fs::create_dir_all(&metadata)?;
    for (name, bytes) in &source.raw {
        let path = metadata.join(format!("{}.json", source.hashes[name]));
        safe::no_links(&path)?;
        if path.exists() {
            if sha256(&fs::read(&path)?) != source.hashes[name] {
                return Err(invalid("asset metadata cache changed"));
            }
        } else {
            safe::write(&path, bytes)?;
        }
    }
    let mut roots = options.bundles.clone();
    let (selected, index) = if options.resolve_dependencies {
        let indices = source
            .entries
            .values()
            .filter(|e| e.name.ends_with(".idx"))
            .collect::<Vec<_>>();
        if indices.len() != 1 {
            return Err(invalid("official index missing/ambiguous"));
        }
        let entry = indices[0];
        if entry.md5.len() != 32 {
            return Err(invalid("index requires full MD5"));
        }
        let (bytes, _) = bundle(client, &root, source, entry, 64 * 1024 * 1024, cancel)?;
        let graph = crate::index::parse(&bytes)?;
        let alternate_root = alternate_root.filter(|_| roots.len() == 1);
        let resolved = roots
            .iter_mut()
            .map(|root| {
                if let Some(name) = crate::index::resolve_root(&graph, root)? {
                    return Ok(name.to_owned());
                }
                if let Some(alternate) = alternate_root
                    && let Some(name) = crate::index::resolve_root(&graph, alternate)?
                {
                    *root = alternate.to_owned();
                    return Ok(name.to_owned());
                }
                Err(invalid(format!("missing indexed bundle {root}")))
            })
            .collect::<Result<Vec<_>>>()?;
        (
            crate::index::closure(&graph, &resolved)?,
            json!({"name":entry.name,"md5":entry.md5,"sha256":sha256(&bytes),"format":"prefix128-flatbuffers-reader1"}),
        )
    } else {
        (options.bundles.clone(), Value::Null)
    };
    let mut inputs = vec![];
    let mut blobs = vec![];
    let mut remaining = options.max_bundle_bytes;
    let mut remote = None;
    for name in &selected {
        check(cancel)?;
        let (bytes, provenance) = if let Some(entry) = source.entries.get(name) {
            bundle(client, &root, source, entry, remaining, cancel)?
        } else {
            if remote.is_none() {
                remote = Some(crate::apk::Source::open(
                    client,
                    &source.client,
                    options.max_bundle_bytes,
                    Duration::from_secs(options.export_timeout_secs),
                    cancel,
                )?);
            }
            let remote = remote.as_mut().unwrap();
            let bytes = remote.member(name, remaining)?;
            (
                bytes,
                json!({"source":"apk_range","identity":remote.identity()}),
            )
        };
        remaining = remaining
            .checked_sub(bytes.len() as u64)
            .ok_or_else(|| invalid("total bundle budget"))?;
        inputs.push(
            json!({"name":name,"sha256":sha256(&bytes),"size":bytes.len(),"provenance":provenance}),
        );
        blobs.push((name.clone(), bytes));
    }
    drop(remote);
    let export_key = sha256(&serde_json::to_vec(
        &json!({"inputs":inputs.iter().map(|v|json!([v["name"],v["sha256"]])).collect::<Vec<_>>(),"exporter":EXPORTER_SHA256,"options":OPTIONS}),
    )?);
    let scope = if options.resolve_dependencies {
        "index_closure"
    } else {
        "explicit_bundle_inputs"
    };
    let source_manifest = json!({"activity_id":options.activity_id,"client_version":source.client,"res_version":source.resource,"source_hashes":source.hashes,"exporter_sha256":EXPORTER_SHA256,"export_options":OPTIONS,"export_key":export_key,"dependency_scope":scope,"requested_bundles":roots,"index":index,"inputs":inputs});
    let identity = sha256(&serde_json::to_vec(&source_manifest)?);
    let destination = root.join("snapshots").join(&identity);
    let reused = destination.exists();
    let prepared = Prepared {
        status: "exported".into(),
        identity: identity.clone(),
        snapshot: destination.clone(),
        reused,
        asset_count: 0,
        res_version: source.resource.clone(),
        client_version: source.client.clone(),
        dependency_scope: scope.into(),
    };
    if reused {
        return open_pin(prepared, options.max_output_bytes, cache_lock);
    }
    let jobs = root.join("jobs");
    fs::create_dir_all(&jobs)?;
    let temporary = tempfile::Builder::new().prefix(".job-").tempdir_in(&jobs)?;
    let job = jobs.join(&sha256(temporary.path().as_os_str().to_string_lossy().as_bytes())[..32]);
    fs::rename(temporary.path(), &job)?;
    safe::write(
        &job.join("source.json"),
        &serde_json::to_vec(&source_manifest)?,
    )?;
    let exports = root.join("exports");
    fs::create_dir_all(&exports)?;
    let export_cache = exports.join(&export_key);
    let assets = if export_cache.exists() {
        let manifest = checked_manifest(&export_cache, options.max_output_bytes)?;
        if manifest.source["export_key"].as_str() != Some(&export_key) {
            return Err(invalid("export cache key mismatch"));
        }
        manifest.assets
    } else {
        let dll = export.prepare_tool(client, &root, cancel)?;
        let input = job.join("input");
        fs::create_dir(&input)?;
        for (name, bytes) in blobs {
            check(cancel)?;
            safe::write(&input.join(name), &bytes)?;
        }
        let output = job.join("exported");
        export.export(
            &dll,
            &input,
            &output,
            &job,
            Duration::from_secs(options.export_timeout_secs),
            options.max_output_bytes,
            cancel,
        )?;
        check(cancel)?;
        let files = safe::files(&output, options.max_output_bytes, 100000)?;
        let mut aliases = BTreeSet::new();
        let mut assets = vec![];
        let staging = job.join("export-cache");
        fs::create_dir(&staging)?;
        for (name, path) in files {
            if !name.to_ascii_lowercase().ends_with(".png") {
                continue;
            }
            let parent = path.parent().unwrap();
            let siblings = fs::read_dir(parent)?
                .filter_map(|v| v.ok())
                .filter(|e| e.path().is_file())
                .count();
            let relative = if siblings == 1 || parent.to_string_lossy().contains('#') {
                let mut parts = name.split('/').collect::<Vec<_>>();
                if parts.len() > 1 {
                    let n = parts.len();
                    parts.remove(n - 2);
                }
                parts.join("/")
            } else {
                name
            };
            let relative = relative.to_lowercase();
            safe::relative(&relative)?;
            if !aliases.insert(relative.clone()) {
                return Err(invalid("PNG normalized path collision"));
            }
            let bytes = fs::read(&path)?;
            let image = decode(&bytes)?;
            let asset = Asset {
                id: relative.clone(),
                path: format!("images/{relative}"),
                sha256: sha256(&bytes),
                size: bytes.len() as u64,
                width: image.width(),
                height: image.height(),
            };
            safe::write(&staging.join(&asset.path), &bytes)?;
            assets.push(asset);
        }
        if assets.is_empty() {
            return Err(invalid("exporter produced no PNG; private job retained"));
        }
        let manifest = Manifest {
            source: source_manifest.clone(),
            assets: assets.clone(),
        };
        safe::write(
            &staging.join("manifest.json"),
            &serde_json::to_vec(&manifest)?,
        )?;
        safe::write(
            &staging.join("READY"),
            sha256(&serde_json::to_vec(&manifest)?).as_bytes(),
        )?;
        check(cancel)?;
        fs::rename(staging, &export_cache)?;
        assets
    };
    let staging = job.join("snapshot");
    fs::create_dir(&staging)?;
    for asset in &assets {
        check(cancel)?;
        let bytes = read_asset(&export_cache, asset)?;
        safe::write(&staging.join(&asset.path), &bytes)?;
    }
    let manifest = Manifest {
        source: source_manifest,
        assets,
    };
    safe::write(
        &staging.join("manifest.json"),
        &serde_json::to_vec(&manifest)?,
    )?;
    safe::write(
        &staging.join("READY"),
        sha256(&serde_json::to_vec(&manifest)?).as_bytes(),
    )?;
    check(cancel)?;
    fs::create_dir_all(destination.parent().unwrap())?;
    fs::rename(staging, &destination)?;
    open_pin(prepared, options.max_output_bytes, cache_lock)
}
fn checked_manifest(path: &Path, budget: u64) -> Result<Manifest> {
    safe::no_links(path)?;
    let files = safe::files(path, budget.saturating_add(16 * 1024 * 1024), 100002)?;
    if path.join("manifest.json").metadata()?.len() > 16 * 1024 * 1024
        || path.join("READY").metadata()?.len() > 1024
    {
        return Err(invalid("snapshot manifest budget"));
    }
    let raw = fs::read(path.join("manifest.json"))?;
    if raw.len() > 16 * 1024 * 1024 || fs::read(path.join("READY"))? != sha256(&raw).as_bytes() {
        return Err(invalid("snapshot READY/hash mismatch"));
    }
    let manifest: Manifest = serde_json::from_slice(&raw)?;
    let mut total = 0u64;
    let mut seen = BTreeSet::new();
    for asset in &manifest.assets {
        if !seen.insert(safe::key(&asset.id)) || asset.path != format!("images/{}", asset.id) {
            return Err(invalid("snapshot asset aliases"));
        }
        total = total
            .checked_add(asset.size)
            .ok_or_else(|| invalid("asset total overflow"))?;
        if total > budget {
            return Err(invalid("snapshot output budget"));
        }
        read_asset(path, asset)?;
    }
    if manifest.assets.is_empty() || files.len() != manifest.assets.len() + 2 {
        return Err(invalid("snapshot unexpected/missing files"));
    }
    Ok(manifest)
}
fn open_pin(mut prepared: Prepared, budget: u64, cache: File) -> Result<SnapshotPin> {
    let root = prepared
        .snapshot
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join(".pins");
    fs::create_dir_all(&root)?;
    let path = root.join(format!("{}.lock", prepared.identity));
    safe::no_links(&path)?;
    let pin = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)?;
    fs2::FileExt::lock_shared(&pin)?;
    let manifest = checked_manifest(&prepared.snapshot, budget)?;
    if sha256(&serde_json::to_vec(&manifest.source)?) != prepared.identity {
        return Err(invalid("snapshot source identity mismatch"));
    }
    prepared.asset_count = manifest.assets.len();
    Ok(SnapshotPin {
        prepared,
        manifest,
        _pin: pin,
        _cache: cache,
    })
}
/// Reopen an immutable exported snapshot. This holds the same cleanup lock as prepare.
pub fn pin(cache: &Path, identity: &str, budget: u64) -> Result<SnapshotPin> {
    if identity.len() != 64
        || !identity
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return Err(invalid("snapshot identity"));
    }
    let root = cache.join("activity-assets");
    let cache_lock = safe::shared_lock(&root)?;
    let snapshot = root.join("snapshots").join(identity);
    let manifest = checked_manifest(&snapshot, budget)?;
    let field = |name: &str| {
        manifest.source[name]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| invalid("snapshot version missing"))
    };
    let prepared = Prepared {
        status: "exported".into(),
        identity: identity.into(),
        snapshot,
        reused: true,
        asset_count: manifest.assets.len(),
        res_version: field("res_version")?,
        client_version: field("client_version")?,
        dependency_scope: field("dependency_scope")?,
    };
    open_pin(prepared, budget, cache_lock)
}

/// Retires completed activity exports under the same lock held by live consumers.
pub fn retire_activities(cache: &Path, expired: &BTreeSet<String>) -> Result<usize> {
    let root = cache.join("activity-assets");
    if expired.is_empty() || !root.is_dir() {
        return Ok(0);
    }
    let _guard = safe::lock(&root)?;
    let valid_key = |name: &str, length| {
        name.len() == length
            && name
                .bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    };
    let mut entries = Vec::new();
    for (group, manifest, length) in [
        ("snapshots", "manifest.json", 64),
        ("exports", "manifest.json", 64),
        ("jobs", "source.json", 32),
    ] {
        let parent = root.join(group);
        if !parent.exists() {
            continue;
        }
        safe::no_links(&parent)?;
        for entry in fs::read_dir(&parent)? {
            let entry = entry?;
            if !valid_key(&entry.file_name().to_string_lossy(), length)
                || !entry.file_type()?.is_dir()
            {
                continue;
            }
            let path = entry.path().join(manifest);
            safe::no_links(&path)?;
            if !path.is_file() {
                continue;
            }
            let mut bytes = Vec::new();
            File::open(path)?
                .take(32 * 1024 * 1024 + 1)
                .read_to_end(&mut bytes)?;
            if bytes.len() > 32 * 1024 * 1024 {
                return Err(invalid("asset manifest exceeds budget"));
            }
            let value: Value = serde_json::from_slice(&bytes)?;
            let source = if group == "jobs" {
                value
            } else {
                value["source"].clone()
            };
            let old = source["activity_id"]
                .as_str()
                .is_some_and(|id| expired.contains(id));
            entries.push((group, entry.path(), source, old));
        }
    }
    let shared_exports: BTreeSet<_> = entries
        .iter()
        .filter(|(kind, _, _, old)| !old && *kind != "exports")
        .filter_map(|(_, _, source, _)| source["export_key"].as_str())
        .collect();
    let mut remove = Vec::new();
    let mut obsolete_bundles = BTreeSet::new();
    let mut retained_bundles = BTreeSet::new();
    for (group, directory, source, old) in &entries {
        let retire = *old
            && (*group != "exports"
                || source["export_key"]
                    .as_str()
                    .is_none_or(|key| !shared_exports.contains(key)));
        let keys = if retire {
            &mut obsolete_bundles
        } else {
            &mut retained_bundles
        };
        if let Some(key) = source["index"]["md5"]
            .as_str()
            .filter(|key| valid_key(key, 32))
        {
            keys.insert(key.to_owned());
        }
        for input in source["inputs"].as_array().into_iter().flatten() {
            let provenance = &input["provenance"];
            match provenance["checksum_kind"].as_str() {
                Some("md5") => {
                    if let Some(key) = provenance["checksum"]
                        .as_str()
                        .filter(|key| valid_key(key, 32))
                    {
                        keys.insert(key.to_owned());
                    }
                }
                Some("opaque_revision_zip_crc") => {
                    let fields = json!([
                        provenance["manifest_sha256"],
                        input["name"],
                        provenance["checksum"]
                    ]);
                    keys.insert(sha256(&serde_json::to_vec(&fields)?));
                }
                _ => (),
            }
        }
        if retire {
            remove.push(directory);
        }
    }
    for key in obsolete_bundles.difference(&retained_bundles) {
        for suffix in ["ab", "json"] {
            let path = root.join("bundles").join(format!("{key}.{suffix}"));
            safe::no_links(&path)?;
            match fs::remove_file(path) {
                Ok(()) => (),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
                Err(error) => return Err(error.into()),
            }
        }
    }
    for path in &remove {
        safe::no_links(path)?;
        fs::remove_dir_all(path)?;
    }
    Ok(remove.len())
}

#[cfg(test)]
mod bundled_tool_tests {
    use super::*;
    #[test]
    fn expired_activity_retires_only_unshared_material() {
        let cache = tempfile::tempdir().unwrap();
        let root = cache.path().join("activity-assets");
        let old = "a".repeat(64);
        let live = "b".repeat(64);
        let export = "c".repeat(64);
        let common = "1".repeat(32);
        let obsolete = "2".repeat(32);
        let source = |activity, exclusive| {
            let mut inputs = vec![json!({"provenance":{"checksum_kind":"md5","checksum":common}})];
            if exclusive {
                inputs.push(json!({"provenance":{"checksum_kind":"md5","checksum":obsolete}}));
            }
            json!({"source":{"activity_id":activity,"export_key":export,"inputs":inputs}})
        };
        for (group, id, content) in [
            ("snapshots", &old, source("closed", true)),
            ("snapshots", &live, source("ongoing", false)),
            ("exports", &export, source("closed", false)),
        ] {
            let dir = root.join(group).join(id);
            fs::create_dir_all(&dir).unwrap();
            fs::write(
                dir.join("manifest.json"),
                serde_json::to_vec(&content).unwrap(),
            )
            .unwrap();
        }
        let bundles = root.join("bundles");
        fs::create_dir(&bundles).unwrap();
        for key in [&obsolete, &common] {
            for suffix in ["ab", "json"] {
                fs::write(bundles.join(format!("{key}.{suffix}")), b"fixture").unwrap();
            }
        }
        assert_eq!(
            retire_activities(cache.path(), &BTreeSet::from(["closed".into()])).unwrap(),
            1
        );
        assert!(!root.join("snapshots").join(old).exists());
        assert!(root.join("snapshots").join(live).exists());
        assert!(root.join("exports").join(export).exists());
        assert!(bundles.join(format!("{common}.ab")).exists());
        assert!(!bundles.join(format!("{obsolete}.ab")).exists());
    }
    #[test]
    #[ignore = "explicit offline validation with a retained pinned release archive"]
    fn bundled_tool_offline() {
        let installation =
            std::env::var_os("PLANNER_TEST_BUNDLE_ROOT").expect("explicit installation root");
        let cache = tempfile::tempdir().unwrap();
        let cancel = Cancellation::new();
        let dll = exporter_at(Path::new(&installation), cache.path(), &cancel).unwrap();
        assert!(dll.is_file());
        assert_eq!(
            exporter_at(Path::new(&installation), cache.path(), &cancel).unwrap(),
            dll
        );
        fs::write(&dll, b"tampered").unwrap();
        assert!(
            exporter_at(Path::new(&installation), cache.path(), &cancel)
                .unwrap_err()
                .to_string()
                .contains("changed")
        );
    }
    #[test]
    fn missing_or_corrupt_bundle_never_uses_a_download_cache() {
        let installation = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let old = cache.path().join("exporter-archives");
        fs::create_dir(&old).unwrap();
        fs::write(
            old.join(format!("{EXPORTER_SHA256}.zip")),
            b"untrusted cached executable",
        )
        .unwrap();
        let cancel = Cancellation::new();
        assert!(
            exporter_at(installation.path(), cache.path(), &cancel)
                .unwrap_err()
                .to_string()
                .contains("bundled")
        );
        let path = installation.path().join(EXPORTER_BUNDLE);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, b"untrusted installed executable").unwrap();
        assert!(
            exporter_at(installation.path(), cache.path(), &cancel)
                .unwrap_err()
                .to_string()
                .contains("SHA256")
        );
        assert!(!cache.path().join("exporters").exists());
    }
}
