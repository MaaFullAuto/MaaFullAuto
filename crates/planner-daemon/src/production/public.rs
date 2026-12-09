//! Official CN resources shared by daily schedules. No account inputs enter this stage.
use super::{Environment, SourceIssue, check, environment_logged, preserve_cancellation};
use crate::Result;
use crossbeam_channel::{Receiver, Sender, bounded, select_biased};
use planner_assets::{Exporter, SnapshotPin, catalog::Catalog, prepare::Source};
use planner_core::config::Snapshot;
use planner_planning::shop::NavigationAssets;
use planner_runtime::{
    cancellation::Cancellation,
    http::Client,
    snapshots::{CoreProbe, Http},
};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, Weak},
    time::Instant,
};

type Navigation = (Arc<NavigationAssets>, Arc<SnapshotPin>);
#[derive(Default)]
pub struct Inputs {
    pub catalog: Option<Arc<Catalog>>,
    pub navigation: BTreeMap<String, Navigation>,
    pub issues: Vec<SourceIssue>,
}

pub struct Batch {
    pub environment: Environment,
    pub inputs: Inputs,
}

struct CachedNavigation {
    source_hashes: BTreeMap<String, String>,
    ui_family: String,
    identity: String,
    assets: Arc<NavigationAssets>,
}

#[derive(Default)]
pub struct Cache {
    directory: PathBuf,
    catalog: Option<Arc<Catalog>>,
    navigation: BTreeMap<String, CachedNavigation>,
}
impl Cache {
    fn catalog(
        &mut self,
        client: &dyn Client,
        path: &Path,
        cancel: &Cancellation,
    ) -> Result<Arc<Catalog>> {
        let commit = planner_assets::catalog::latest_commit(client, cancel)?;
        if let Some(catalog) = &self.catalog
            && catalog.game.commit == commit
        {
            return Ok(catalog.clone());
        }
        let catalog = Arc::new(planner_assets::catalog::load_commit(
            client, path, &commit, cancel,
        )?);
        self.catalog = Some(catalog.clone());
        Ok(catalog)
    }

    #[allow(clippy::too_many_arguments)]
    fn navigation(
        &mut self,
        id: &str,
        ui: &str,
        source: &Source,
        path: &Path,
        client: &dyn Client,
        exporter: &dyn Exporter,
        cancel: &Cancellation,
    ) -> Result<Navigation> {
        const BUDGET: u64 = 128 * 1024 * 1024;
        if let Some(old) = self.navigation.get(id)
            && &old.source_hashes == source.hashes()
            && old.ui_family == ui
            && let Ok(pin) = planner_assets::prepare::pin(path, &old.identity, BUDGET)
        {
            return Ok((old.assets.clone(), Arc::new(pin)));
        }
        let options = planner_assets::Options {
            activity_id: id.into(),
            bundles: vec![format!("activity/[uc]{id}.ab")],
            resolve_dependencies: true,
            max_bundle_bytes: 64 * 1024 * 1024,
            max_output_bytes: BUDGET,
            export_timeout_secs: 120,
        };
        let pin = planner_assets::prepare::prepare_from_source(
            client,
            exporter,
            path,
            &options,
            Some(&format!("activity/[uc]{ui}.ab")),
            source,
            cancel,
        )?;
        let selected = if pin.manifest.source["requested_bundles"][0] == options.bundles[0] {
            id
        } else {
            ui
        };
        let assets = Arc::new(planner_assets::navigation::build(&pin, selected)?);
        self.navigation.insert(
            id.into(),
            CachedNavigation {
                source_hashes: source.hashes().clone(),
                ui_family: ui.into(),
                identity: pin.prepared.identity.clone(),
                assets: assets.clone(),
            },
        );
        Ok((assets, Arc::new(pin)))
    }

    pub fn inputs(
        &mut self,
        env: &Environment,
        client: &dyn Client,
        exporter: &dyn Exporter,
        now: i64,
        cancel: &Cancellation,
        log: &dyn Fn(&str, &str),
    ) -> Result<Inputs> {
        check(cancel)?;
        if self.directory != env.cache {
            *self = Self {
                directory: env.cache.clone(),
                ..Default::default()
            };
        }
        let mut result = Inputs::default();
        let catalog = match self.catalog(client, &env.cache, cancel) {
            Ok(catalog) => catalog,
            Err(error) => {
                preserve_cancellation(error.as_ref(), cancel)?;
                result.issues.push(SourceIssue::Catalog(error.to_string()));
                return Ok(result);
            }
        };
        result.catalog = Some(catalog.clone());
        let plans = match planner_planning::shop::prepare_shops(
            &catalog.game,
            &env.activity,
            now,
            &BTreeMap::new(),
            &[],
        ) {
            Ok(plans) if plans.len() <= 16 => plans,
            other => {
                let reason = other.err().map_or_else(
                    || "active navigation preparation budget exceeded".into(),
                    |e| e.to_string(),
                );
                result.issues.push(SourceIssue::Navigation {
                    activity_id: None,
                    reason,
                });
                return Ok(result);
            }
        };
        self.navigation
            .retain(|id, _| plans.iter().any(|p| &p.activity_id == id));
        if plans.is_empty() {
            return Ok(result);
        }
        let source = planner_assets::prepare::source(client, cancel);
        if let Err(error) = &source {
            preserve_cancellation(error, cancel)?;
        }
        for plan in plans {
            check(cancel)?;
            log(
                "activity",
                &format!("官服活动「{}」正在核对导航资源。", plan.name),
            );
            let asset = (|| -> Result<_> {
                let ui = planner_assets::navigation::ui_id(&catalog.game, &plan.activity_id)?;
                let source = source.as_ref().map_err(|e| e.to_string())?;
                self.navigation(
                    &plan.activity_id,
                    &ui,
                    source,
                    &env.cache,
                    client,
                    exporter,
                    cancel,
                )
            })();
            match asset {
                Ok(nav) => {
                    result.navigation.insert(plan.activity_id, nav);
                }
                Err(error) => {
                    preserve_cancellation(error.as_ref(), cancel)?;
                    result.issues.push(SourceIssue::Navigation {
                        activity_id: Some(plan.activity_id),
                        reason: error.to_string(),
                    });
                }
            }
        }
        Ok(result)
    }
}

struct LastCheck {
    directory: PathBuf,
    base: Option<PathBuf>,
    finished: Instant,
    batch: Weak<Batch>,
}

pub struct Preparation {
    gate: Receiver<()>,
    release: Sender<()>,
    state: Mutex<(Cache, Option<LastCheck>)>,
}
impl Default for Preparation {
    fn default() -> Self {
        let (release, gate) = bounded(1);
        release.send(()).unwrap();
        Self {
            gate,
            release,
            state: Default::default(),
        }
    }
}
struct Permit<'a>(&'a Sender<()>);
impl Drop for Permit<'_> {
    fn drop(&mut self) {
        let _ = self.0.send(());
    }
}
impl Preparation {
    #[allow(clippy::too_many_arguments)]
    pub fn check(
        &self,
        config: &Snapshot,
        client: &dyn Client,
        exporter: &dyn Exporter,
        http: &dyn Http,
        probe: &dyn CoreProbe,
        cancel: &Cancellation,
        clock: &dyn Fn() -> i64,
        log: &dyn Fn(&str, &str),
    ) -> Result<Arc<Batch>> {
        let arrived = Instant::now();
        select_biased! {
            recv(cancel.signal()) -> _ => return Err(planner_runtime::Error::Cancelled.into()),
            recv(self.gate) -> permit => permit?,
        }
        let _permit = Permit(&self.release);
        check(cancel)?;
        let (cache, last) = &mut *self.state.lock().unwrap();
        let core = &config.config.maa_core;
        if let Some(check) = last
            && check.finished >= arrived
            && check.directory == core.directory
            && check.base == core.resource_dir
            && let Some(batch) = check.batch.upgrade()
        {
            return Ok(batch);
        }
        let environment = environment_logged(config, http, probe, cancel, clock, log)?;
        let inputs = cache.inputs(&environment, client, exporter, clock(), cancel, log)?;
        check(cancel)?;
        let batch = Arc::new(Batch {
            environment,
            inputs,
        });
        *last = Some(LastCheck {
            directory: core.directory.clone(),
            base: core.resource_dir.clone(),
            finished: Instant::now(),
            batch: Arc::downgrade(&batch),
        });
        Ok(batch)
    }
}
