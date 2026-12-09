use super::*;
#[derive(Clone)]
pub struct Environment {
    pub pins: Vec<Arc<planner_runtime::snapshots::Pin>>,
    pub snapshots_root: std::path::PathBuf,
    pub cache: std::path::PathBuf,
    pub library: std::path::PathBuf,
    pub core_version: String,
    pub base_resource: std::path::PathBuf,
    pub navigation_root: std::path::PathBuf,
    pub activity: planner_planning::activity::ActivityData,
}
/// Snapshot APIs publish new trees; neither shared Core nor GUI resources are edited.
pub fn environment_logged(
    config: &planner_core::config::Snapshot,
    http: &dyn planner_runtime::snapshots::Http,
    probe: &dyn planner_runtime::snapshots::CoreProbe,
    cancel: &Cancellation,
    clock: &dyn Fn() -> i64,
    progress: &dyn Fn(&str, &str),
) -> Result<Environment> {
    check(cancel)?;
    let snapshots_root = config.config.maa_core.directory.join("snapshots");
    let cache = config.config.maa_core.directory.join("cache");
    fs::create_dir_all(&cache)?;
    planner_runtime::cache::reject_reparse(&cache)?;
    let store = planner_runtime::snapshots::SnapshotStore::new(&snapshots_root)?;
    progress("core", "正在核对 MAA Core 版本和本地缓存。");
    let dev_override = std::env::var_os("MAA_FULLAUTO_CORE_LIBRARY")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from);
    let core = store.resolve_core(
        config.config.maa_core.core_mode,
        dev_override.as_deref(),
        config.config.maa_core.resource_dir.as_deref(),
        http,
        probe,
    )?;
    progress(
        "core",
        &format!(
            "{}已就绪，版本 {}。",
            if core.custom {
                "本地调试 MAA Core "
            } else if config.config.maa_core.core_mode == planner_core::config::CoreMode::Patched {
                "Patched MAA Core "
            } else {
                "Official MAA Core "
            },
            core.version
        ),
    );
    check(cancel)?;
    let base = config
        .config
        .maa_core
        .resource_dir
        .clone()
        .or_else(|| {
            core.base_resource_root
                .as_ref()
                .map(|root| root.join("resource"))
        })
        .ok_or("base resource directory absent")?;
    progress("resources", "正在获取、合并并校验 MAA 公共资源。");
    let resource=store.update_resources(&base,http,"https://raw.githubusercontent.com/MaaAssistantArknights/MaaResource/main/resource/version.json","https://github.com/MaaAssistantArknights/MaaResource/archive/refs/heads/main.zip","MaaResource-main/resource")?;
    check(cancel)?;
    progress("resources", "MAA 公共资源准备完成。");
    progress("hot_update", "正在获取并校验 MAA 热更新资源。");
    let hot = store.prepare_hot_update(http, "https://api.maa.plus/MaaAssistantArknights/api")?;
    check(cancel)?;
    progress("hot_update", "MAA 热更新资源准备完成。");
    let activity_path = hot.snapshot.directory.join("gui/StageActivityV2.json");
    planner_runtime::cache::reject_reparse(&activity_path)?;
    let mut bytes = vec![];
    fs::File::open(activity_path)?
        .take(16 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > 16 * 1024 * 1024 {
        return Err("activity data byte budget exceeded".into());
    }
    let value: Value =
        serde_json::from_slice(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes))?;
    let activity = planner_planning::activity::parse_activity_data(&value)?;
    planner_planning::activity::validate_active_recommendations(&activity, clock())?;
    let library = core.library;
    let core_version = core.version;
    let base_resource = resource.snapshot.directory.join("resource");
    let navigation_root = hot.snapshot.directory.clone();
    let mut pins = Vec::new();
    for pin in core.pins {
        pins.push(Arc::new(pin));
    }
    pins.push(Arc::new(resource));
    pins.push(Arc::new(hot));
    Ok(Environment {
        pins,
        snapshots_root,
        cache,
        library,
        core_version,
        base_resource,
        navigation_root,
        activity,
    })
}
pub(crate) struct SnapshotHttp<'a> {
    source: SnapshotSource<'a>,
    cancel: &'a Cancellation,
}

enum SnapshotSource<'a> {
    Public(&'a dyn Client),
    Preparation(&'a planner_runtime::snapshots::PublicHttp),
}

impl<'a> SnapshotHttp<'a> {
    pub(crate) fn public(client: &'a dyn Client, cancel: &'a Cancellation) -> Self {
        Self {
            source: SnapshotSource::Public(client),
            cancel,
        }
    }

    pub(crate) fn preparation(
        http: &'a planner_runtime::snapshots::PublicHttp,
        cancel: &'a Cancellation,
    ) -> Self {
        Self {
            source: SnapshotSource::Preparation(http),
            cancel,
        }
    }
}

impl planner_runtime::snapshots::Http for SnapshotHttp<'_> {
    fn core_archive(
        &self,
        url: &str,
        size: u64,
        destination: &std::path::Path,
    ) -> planner_runtime::Result<bool> {
        let native_client;
        let client = match self.source {
            SnapshotSource::Public(client) if client.core_release_ranges() => client,
            SnapshotSource::Public(_) => return Ok(false),
            SnapshotSource::Preparation(_) => {
                native_client = planner_runtime::http::PublicClient::new()?;
                &native_client
            }
        };
        planner_runtime::snapshots::selected_core_archive(
            client,
            url,
            size,
            destination,
            self.cancel,
        )?;
        Ok(true)
    }
    fn download(
        &self,
        url: &str,
        output: &mut dyn std::io::Write,
        max_bytes: u64,
    ) -> planner_runtime::Result<u64> {
        if self.cancel.is_cancelled() {
            return Err(planner_runtime::Error::Cancelled);
        }
        struct Checked<'a> {
            output: &'a mut dyn std::io::Write,
            cancel: &'a Cancellation,
            count: u64,
            limit: u64,
        }
        impl std::io::Write for Checked<'_> {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                if self.cancel.is_cancelled() {
                    return Err(std::io::Error::other("preparation cancelled"));
                }
                if self.count.saturating_add(bytes.len() as u64) > self.limit {
                    return Err(std::io::Error::other("snapshot response byte budget"));
                }
                let count = self.output.write(bytes)?;
                self.count += count as u64;
                Ok(count)
            }
            fn flush(&mut self) -> std::io::Result<()> {
                self.output.flush()
            }
        }
        let mut writer = Checked {
            output,
            cancel: self.cancel,
            count: 0,
            limit: max_bytes,
        };
        let status = match self.source {
            SnapshotSource::Public(client) => {
                let mut request = Request::get(url, max_bytes);
                request.required_status = Some(200);
                request.identity_encoding = true;
                request.timeout = Duration::from_secs(180);
                Some(client.download(&request, &mut writer)?.status)
            }
            SnapshotSource::Preparation(http) => {
                planner_runtime::snapshots::Http::download(http, url, &mut writer, max_bytes)?;
                None
            }
        };
        if self.cancel.is_cancelled() {
            return Err(planner_runtime::Error::Cancelled);
        }
        if status.is_some_and(|status| status != 200) {
            return Err(planner_runtime::Error::Invalid(
                "snapshot HTTP response status".into(),
            ));
        }
        Ok(writer.count)
    }
}
