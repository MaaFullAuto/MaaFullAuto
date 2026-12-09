use super::copilot_source::DailyCollections;
use super::*;
pub fn validate_account(
    observation: &crate::account::Observation,
    profile: &str,
    after: Option<i64>,
    now: i64,
) -> Result<()> {
    let actual = observation
        .info
        .player_info
        .pointer("/status/storeTs")
        .and_then(Value::as_i64)
        .ok_or("account storeTs absent")?;
    if observation.profile != profile
        || observation.store_ts != actual
        || actual <= 0
        || actual > observation.fetched_at
        || observation.fetched_at <= 0
        || observation.fetched_at > now.saturating_add(180)
    {
        return Err("account observation identity or timestamp invalid".into());
    }
    if after.is_some_and(|barrier| actual <= barrier) {
        return Err("account storeTs has not passed the required observation barrier".into());
    }
    Ok(())
}
pub fn bound_navigation(
    facts: &crate::daily::PreparationFacts,
    plans: &[planner_planning::shop::ShopPlan],
) -> BTreeMap<String, planner_planning::shop::NavigationStatus> {
    plans
        .iter()
        .filter_map(|plan| {
            facts
                .navigation_bindings
                .get(&plan.activity_id)
                .filter(|fact| {
                    fact.fingerprint == plan.fingerprint
                        && fact.navigation_revision == plan.navigation_revision
                })
                .map(|fact| (plan.activity_id.clone(), fact.status))
        })
        .collect()
}
#[derive(Debug, Clone)]
pub enum SourceIssue {
    Account {
        reason: String,
        owners: Vec<String>,
    },
    Catalog(String),
    Copilot {
        reason: String,
        owners: Vec<String>,
    },
    Navigation {
        activity_id: Option<String>,
        reason: String,
    },
}
pub struct PlanningData {
    pub graph_assets: planner_planning::graph_assets::GraphAssets,
    pub switch_account_name: Option<String>,
    pub source_issues: Vec<SourceIssue>,
    pub account: Option<crate::account::Observation>,
    pub catalog: Option<Arc<planner_assets::catalog::Catalog>>,
    pub activity: planner_planning::activity::ActivityData,
    pub copilot: CopilotSnapshot,
    pub navigation: BTreeMap<String, planner_planning::shop::NavigationAssets>,
    pub asset_pins: Vec<Arc<planner_assets::SnapshotPin>>,
    pub sources: FrozenSources,
    pub sss_auto: Option<planner_planning::daily::SssAutoInput>,
}
#[allow(clippy::too_many_arguments)]
pub fn load_data(
    config: &planner_core::config::Snapshot,
    request: &crate::daily::DailyRequest,
    environment: &Environment,
    account_source: &dyn crate::account::Source,
    client: &dyn Client,
    public: &public::Inputs,
    clock: &dyn Fn() -> i64,
    cancel: &Cancellation,
) -> Result<PlanningData> {
    use planner_planning::daily::{BusinessKind, eligible_task_indices};
    check(cancel)?;
    let graph_assets = planner_planning::graph_assets::GraphAssets::load(
        config.config.maa_core.graph_overrides.as_deref(),
    )?;
    let definition = &request.occurrence.definition;
    let schedule = &definition.schedule;
    let switch_account_name = if let Some(profile) = &definition.profile
        && schedule.core.get("StartUp", "account_name").is_none()
    {
        crate::account::switch_account_name(&config.config.skland.auth_dir, profile, cancel)?
    } else {
        None
    };
    let sources = frozen_sources(definition, cancel)?;
    let now = clock();
    let selected: BTreeSet<_> = request.occurrence.selected_ids.iter().cloned().collect();
    let previous = request
        .occurrence
        .activity_scope
        .as_ref()
        .map(|_| request.occurrence.business_manifest.as_slice());
    let pending = previous.map(|_| &selected);
    let eligible = eligible_task_indices(schedule, now, previous, pending)?;
    let ordinary = eligible
        .iter()
        .any(|index| schedule.tasks[*index].ordinary_fight());
    let clearance_owners: Vec<_> = eligible
        .iter()
        .filter(|index| schedule.tasks[**index].task_type == "Clearance")
        .map(|index| format!("task:{index}"))
        .collect();
    let reward_ids: BTreeSet<_> = previous
        .into_iter()
        .flatten()
        .filter(|b| pending.is_some_and(|p| p.contains(&b.id)))
        .filter_map(|b| match &b.kind {
            BusinessKind::Reward { activity_id, .. } => Some(activity_id.clone()),
            _ => None,
        })
        .collect();
    let fight_slot = planner_planning::daily::sidestory_fight_slot(schedule, now, previous)?;
    let mut activity = planner_planning::daily::restrict_activity(
        &environment.activity,
        request.occurrence.activity_scope.as_deref(),
    );
    // Annihilation reads the activity calendar for its weekly quota policy.
    let fight_calendar = eligible
        .iter()
        .any(|index| schedule.tasks[*index].task_type == "Fight");
    if !fight_calendar && clearance_owners.is_empty() {
        activity.side_stories.retain(|story| {
            request
                .occurrence
                .activity_scope
                .as_ref()
                .is_some_and(|scopes| {
                    scopes.iter().any(|scope| {
                        fight_slot.is_some()
                            && scope.key == story.key
                            && scope.name == story.name
                            && scope.available_from == story.window.starts_at
                            && scope.available_until == story.window.ends_at
                            && scope.activity_ids.iter().any(|id| reward_ids.contains(id))
                    })
                })
        });
    }
    let active_sidestory = activity.active_side_stories(now).next().is_some();
    let active = (ordinary || (fight_slot.is_some() && !reward_ids.is_empty())) && active_sidestory;
    let clearance = !clearance_owners.is_empty() && active_sidestory;
    let mut source_issues = vec![];
    let auto_sss_task = eligible
        .iter()
        .map(|index| &schedule.tasks[*index])
        .find(|task| task.task_type == "SSSCopilot" && task.file.is_none());
    let account_owners: Vec<_> = eligible
        .iter()
        .filter(|index| {
            let task = &schedule.tasks[**index];
            task.task_type == "Fight"
                || (clearance && task.task_type == "Clearance")
                || task.sss_formation().is_some()
                || (task.task_type == "SSSCopilot" && task.file.is_none())
                || task.strategy == planner_core::config::Strategy::Expert
                || task
                    .processing
                    .as_ref()
                    .is_some_and(planner_core::config::Processing::is_active)
        })
        .map(|index| format!("task:{index}"))
        .collect();
    let account = if account_owners.is_empty() {
        None
    } else {
        let result = (|| -> Result<crate::account::Observation> {
            let observation =
                account_source.fetch(config, &request.occurrence.profile, clock(), cancel)?;
            check(cancel)?;
            validate_account(
                &observation,
                &request.occurrence.profile,
                request.observation_after,
                clock(),
            )?;
            Ok(observation)
        })();
        match result {
            Ok(observation) => Some(observation),
            Err(error) => {
                preserve_cancellation(error.as_ref(), cancel)?;
                source_issues.push(SourceIssue::Account {
                    reason: error.to_string(),
                    owners: account_owners,
                });
                None
            }
        }
    };
    let catalog_needed = active
        || clearance
        || auto_sss_task.is_some()
        || eligible.iter().any(|index| {
            let task = &schedule.tasks[*index];
            task.task_type == "Fight" || task.processing.is_some()
        });
    let catalog = catalog_needed.then(|| public.catalog.clone()).flatten();
    if catalog_needed {
        source_issues.extend(
            public
                .issues
                .iter()
                .filter(|i| matches!(i, SourceIssue::Catalog(_)))
                .cloned(),
        );
    }
    let mut completed = known_clears(request);
    if let (Some(catalog), Some(account)) = (&catalog, &account) {
        let observed = planner_planning::progress::observe(
            &catalog.game,
            &activity,
            &account.info.player_info,
            account.fetched_at,
            clock(),
        );
        planner_planning::progress::extend(&mut completed, &observed);
    }
    if let Some(catalog) = &catalog {
        planner_planning::progress::apply_reopen_runs(
            &mut completed,
            &catalog.game,
            &activity,
            &request.facts.reopen_runs,
            clock(),
        )?;
    }
    let mut copilot = CopilotSnapshot::default();
    if clearance && let Some(catalog) = catalog.as_ref() {
        let result = (|| -> Result<()> {
            let Some(account) = &account else {
                return Ok(());
            };
            if !planner_planning::automatic::clearance_needed(
                &catalog.game,
                &activity,
                &completed,
                clock(),
            )? {
                return Ok(());
            }
            let Ok(roster) = planner_planning::copilot::observe_operator_roster(
                &account.info.cultivate,
                &account.info.player_info,
            ) else {
                return Ok(());
            };
            let mut source = DailyCollections {
                source: CopilotSource::new(client, cancel),
                snapshot: &mut copilot,
            };
            graph_assets.with(|| {
                planner_planning::automatic::prepare_automatic_from(
                    &mut source,
                    &catalog.game,
                    &activity,
                    &roster,
                    &completed,
                    clock(),
                )
            })?;
            Ok(())
        })();
        if let Err(error) = result {
            preserve_cancellation(error.as_ref(), cancel)?;
            source_issues.push(SourceIssue::Copilot {
                reason: error.to_string(),
                owners: clearance_owners,
            });
        }
    }
    let mut navigation = BTreeMap::new();
    let mut asset_pins = vec![];
    if active {
        let wanted = |id: &str| ordinary || reward_ids.contains(id);
        for (id, (assets, pin)) in &public.navigation {
            if wanted(id) {
                navigation.insert(id.clone(), assets.as_ref().clone());
                asset_pins.push(pin.clone());
            }
        }
        source_issues.extend(public.issues.iter().filter(|issue| matches!(issue,
            SourceIssue::Navigation {activity_id, ..} if activity_id.as_deref().is_none_or(&wanted)
        )).cloned());
    }
    let sss_auto = if let Some(sss_task) = auto_sss_task {
        if let Some(account) = &account {
            match account.info.routine(now) {
                Ok(routine) => {
                    let reward_complete = routine.sss_reward_complete();
                    let proxy_shortage_today = sss_task.strategy
                        == planner_core::config::Strategy::Expert
                        && chrono::DateTime::from_timestamp(now, 0)
                            .map(|dt| planner_core::time::game_day(dt).to_string())
                            .is_some_and(|day| {
                                request.facts.sss_proxy_shortage_day.as_deref()
                                    == Some(day.as_str())
                            });
                    let proxy_runs = if proxy_shortage_today {
                        0
                    } else {
                        routine.sss_proxy_runs_needed()
                    };
                    let season = catalog.as_ref().and_then(|cat| {
                        planner_assets::catalog::load_climb_tower(
                            client,
                            &environment.cache,
                            &cat.game.commit,
                            cancel,
                        )
                        .ok()
                        .and_then(|table| planner_planning::sss::active_season(&table, now))
                    });
                    // Collect all unrecorded big-cycle slots (2 maps × standard/emergency) in order.
                    // Old season records are ignored automatically when `season.season_id` rotates.
                    let mut pending_slots = Vec::new();
                    if let Some(s) = &season {
                        let cleared = request.facts.sss_cleared.get(&s.season_id);
                        let roster = planner_planning::copilot::observe_operator_roster(
                            &account.info.cultivate,
                            &account.info.player_info,
                        )
                        .ok();
                        let tool_men =
                            planner_planning::sss::merged_tool_men(sss_task.sss_tool_men.as_ref());
                        let mut copilot_cache: BTreeMap<String, Option<serde_json::Value>> =
                            BTreeMap::new();
                        let mut source = CopilotSource::new(client, cancel);
                        for tower in &s.towers {
                            for emergency in [false, true] {
                                let already = cleared.is_some_and(|set| {
                                    set.contains(&(tower.id.clone(), emergency))
                                });
                                if already {
                                    continue;
                                }
                                let doc = if let Some(cached) = copilot_cache.get(&tower.name) {
                                    cached.clone()
                                } else {
                                    let fetched = roster.as_ref().and_then(|r| {
                                        source
                                            .sss_script(&tower.name, &tool_men, r)
                                            .ok()
                                            .flatten()
                                            .map(|s| s.document)
                                    });
                                    copilot_cache.insert(tower.name.clone(), fetched.clone());
                                    fetched
                                };
                                pending_slots.push(planner_planning::daily::SssAutoSlot {
                                    tower_id: tower.id.clone(),
                                    stage_name: tower.name.clone(),
                                    emergency,
                                    copilot_document: doc,
                                });
                            }
                        }
                    }
                    let proxy_target = season
                        .as_ref()
                        .and_then(|s| s.towers.first())
                        .map(|t| (t.id.clone(), t.name.clone()));
                    Some(planner_planning::daily::SssAutoInput {
                        reward_complete,
                        season,
                        pending_slots,
                        proxy_target,
                        proxy_runs,
                    })
                }
                Err(_) => None,
            }
        } else {
            None
        }
    } else {
        None
    };
    check(cancel)?;
    Ok(PlanningData {
        graph_assets,
        switch_account_name,
        source_issues,
        account,
        catalog,
        activity,
        copilot,
        navigation,
        asset_pins,
        sources,
        sss_auto,
    })
}
fn known_clears(
    request: &crate::daily::DailyRequest,
) -> BTreeMap<String, BTreeSet<planner_planning::catalog::StageKey>> {
    let mut completed = request.facts.completed.clone();
    for (activity, stages) in &request.occurrence.cleared_this_run {
        completed
            .entry(activity.clone())
            .or_default()
            .extend(stages.iter().cloned());
    }
    completed
}

/// Every policy sees the same raw observation and the same six-table commit.
pub fn compose(
    request: &crate::daily::DailyRequest,
    data: &PlanningData,
    cache: &std::path::Path,
    now: i64,
    pending: Option<&BTreeSet<String>>,
) -> Result<planner_planning::daily::DailyPlan> {
    let schedule = &request.occurrence.definition.schedule;
    let facts = &request.facts;
    if let Some(account) = &data.account {
        validate_account(
            account,
            &request.occurrence.profile,
            request.observation_after,
            now,
        )?;
    }
    let observations = match (&data.catalog, &data.account) {
        (Some(catalog), Some(account)) => planner_planning::progress::observe(
            &catalog.game,
            &data.activity,
            &account.info.player_info,
            account.fetched_at,
            now,
        ),
        _ => vec![],
    };
    let mut completed = known_clears(request);
    planner_planning::progress::extend(&mut completed, &observations);
    if let Some(catalog) = &data.catalog {
        planner_planning::progress::apply_reopen_runs(
            &mut completed,
            &catalog.game,
            &data.activity,
            &facts.reopen_runs,
            now,
        )?;
    }
    let plans = if let Some(catalog) = &data.catalog {
        planner_planning::shop::prepare_shops(
            &catalog.game,
            &data.activity,
            now,
            &data.navigation,
            &schedule.sidestory.shop_blacklist,
        )
        .unwrap_or_default()
    } else {
        vec![]
    };
    let navigation_status = bound_navigation(facts, &plans);
    let mut claim_rois = BTreeMap::new();
    for plan in &plans {
        let key = planner_planning::rewards::reward_roi_key(plan);
        let roi = facts
            .claim_rois
            .get(&key)
            .copied()
            .filter(|roi| planner_planning::rewards::valid_roi(*roi))
            .or_else(|| planner_assets::roi::load(cache, &key));
        if let Some(roi) = roi {
            claim_rois.insert(key, roi);
        }
    }
    let processing_catalog=data.catalog.as_ref().map(|catalog|json!({"commit":catalog.game.commit,"building_data":catalog.building_data,"item_table":catalog.item_table}));
    let mut plan = data.graph_assets.with(|| {
        planner_planning::daily::prepare_daily(
            schedule,
            now,
            &data.sources,
            planner_planning::daily::FullDailyContext {
                previous_businesses: request
                    .occurrence
                    .activity_scope
                    .as_ref()
                    .map(|_| request.occurrence.business_manifest.as_slice()),
                frozen_activity_scope: request.occurrence.activity_scope.as_deref(),
                weekly_override: None,
                account: data
                    .account
                    .as_ref()
                    .map(|a| planner_planning::daily::PlayerSnapshot {
                        cultivate: &a.info.cultivate,
                        player_info: &a.info.player_info,
                    }),
                activity: &data.activity,
                catalog: data.catalog.as_ref().map(|c| &c.game),
                processing_catalog: processing_catalog.as_ref(),
                campaign_table: data.catalog.as_ref().map(|c| &c.campaign_table),
                copilot: &data.copilot,
                completed: &completed,
                normal_observations: &observations,
                navigation: &data.navigation,
                shop_proofs: &facts.shop_proofs,
                navigation_status: &navigation_status,
                claim_rois: &claim_rois,
                pending,
                manual_entry: request.manual_entry.as_deref(),
                sss_auto: data.sss_auto.as_ref(),
            },
        )
    })?;
    if let Some(login) = &data.switch_account_name
        && let Some(startup) = plan.tasks.iter_mut().find(|t| t.task_type == "StartUp")
    {
        startup.params.insert("account_name".into(), json!(login));
    }
    plan.normal_zone_completions = observations;
    let catalog_owners: Vec<_> = plan
        .diagnostics
        .iter()
        .flat_map(|diagnostic| diagnostic.owners.iter().cloned())
        .collect();
    for issue in &data.source_issues {
        let (kind, reason, owners) = match issue {
            SourceIssue::Account { reason, owners } => {
                ("source:account", reason.clone(), owners.clone())
            }
            SourceIssue::Copilot { reason, owners } => {
                ("source:copilot", reason.clone(), owners.clone())
            }
            SourceIssue::Catalog(reason) => {
                ("source:catalog", reason.clone(), catalog_owners.clone())
            }
            SourceIssue::Navigation {
                activity_id,
                reason,
            } => {
                let mut owners: Vec<_> = plan
                    .businesses
                    .iter()
                    .filter_map(|b| match &b.kind {
                        planner_planning::daily::BusinessKind::Reward {
                            activity_id: id, ..
                        } if activity_id.as_ref().is_none_or(|expected| expected == id) => {
                            Some(b.id.clone())
                        }
                        _ => None,
                    })
                    .collect();
                for phase in &plan.shops {
                    if activity_id
                        .as_ref()
                        .is_none_or(|expected| expected == &phase.plan.activity_id)
                        && let Some(task) = plan.tasks.get(phase.after_task)
                        && !owners.contains(&task.business_id)
                    {
                        owners.push(task.business_id.clone());
                    }
                }
                ("source:navigation", reason.clone(), owners)
            }
        };
        plan.diagnostics
            .push(planner_planning::daily::PreparationDiagnostic {
                kind: kind.into(),
                reason,
                owners,
            });
    }
    Ok(plan)
}
/// Converts only admitted identities. It never infers ownership from an ID prefix.
/// Freeze a fully observed plan and its executor request. No action is submitted here.
#[allow(clippy::too_many_arguments)]
pub fn assemble(
    request: &crate::daily::DailyRequest,
    root: &std::path::Path,
    environment: Environment,
    data: PlanningData,
    template: &planner_runtime::core::RunSpec,
    emulator_name: &str,
    clock: &dyn Fn() -> i64,
    cancel: &Cancellation,
) -> Result<crate::runtime::Prepared> {
    use crate::runtime::{AssetDependency, Binding, Dependency, Prepared};
    use planner_execution::{
        request::ExecutorRequest,
        resources::{AdmittedPlan, ResourceLayout, materialize},
    };
    use std::io::Write;
    check(cancel)?;
    let selected: BTreeSet<_> = request.occurrence.selected_ids.iter().cloned().collect();
    let pending = request
        .occurrence
        .activity_scope
        .as_ref()
        .map(|_| &selected);
    let observed_at = clock();
    let mut plan = compose(request, &data, &environment.cache, observed_at, pending)?;
    let frozen_at = clock();
    if frozen_at != observed_at {
        plan = compose(request, &data, &environment.cache, frozen_at, pending)?;
    }
    let dynamic = planner_execution::request::DynamicContext {
        commerce_resume: request.occurrence.commerce_resume.clone(),
        rescue_on_demand: plan.annihilation_rescue.is_some(),
        rescue_source: None,
    };
    let day = planner_core::time::game_day(
        chrono::DateTime::from_timestamp(frozen_at, 0).ok_or("invalid planning time")?,
    )
    .to_string();
    request.facts.apply_daily_mall_limits(&day, &mut plan.tasks);
    let admitted = AdmittedPlan::freeze(plan)?;
    let proof = root.join("daily-plan.json");
    let mut file = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&proof)?;
    file.write_all(&serde_json::to_vec(&admitted)?)?;
    file.sync_all()?;
    crate::security::protect(&proof)?;
    let manifest = admitted.plan.businesses.clone();
    let activity_scope = admitted.plan.activity_scope.clone();
    let diagnostics = admitted.plan.diagnostics.clone();
    let dependencies = environment
        .pins
        .iter()
        .map(|pin| Dependency {
            root: environment.snapshots_root.clone(),
            id: pin.snapshot.id.clone(),
        })
        .collect();
    let asset_dependencies = data
        .asset_pins
        .iter()
        .map(|pin| AssetDependency {
            cache: environment.cache.clone(),
            id: pin.prepared.identity.clone(),
            budget: 128 * 1024 * 1024,
        })
        .collect();
    let (spec, executor_request, initial_report) = if admitted.plan.tasks.is_empty() {
        let outcome = planner_execution::ExecutionOutcome {
            attempt_id: request.attempt_id.clone(),
            status: if manifest.iter().any(|b| {
                matches!(
                    b.state,
                    planner_planning::daily::PreparedState::Failed { .. }
                )
            }) {
                planner_execution::ExecutionStatus::Failed
            } else {
                planner_execution::ExecutionStatus::Finished
            },
            businesses: vec![],
            ledger: vec![],
            callback_logs: vec![],
            interrupted_businesses: vec![],
            reason: Some("pure_preparation_result".into()),
        };
        (
            None,
            None,
            Some(business_report(
                outcome,
                &manifest,
                &proof.to_string_lossy(),
            )?),
        )
    } else {
        let prepared = materialize(
            &admitted,
            root,
            "execution",
            &ResourceLayout {
                core_library: environment.library.clone(),
                base_resource: environment.base_resource.clone(),
                navigation_root: environment.navigation_root.clone(),
                client_type: admitted
                    .plan
                    .client_type
                    .clone()
                    .unwrap_or_else(|| "Official".into()),
            },
        )?;
        let executor = ExecutorRequest::new(template, prepared, dynamic)?;
        executor.validate()?;
        (Some(executor.spec.clone()), Some(executor), None)
    };
    check(cancel)?;
    Ok(Prepared {
        binding: Binding {
            activity_lifetimes: data
                .catalog
                .as_ref()
                .map(|c| crate::activity_state::catalog_windows(&c.game.activity_table))
                .unwrap_or_default(),
            profile: request.occurrence.profile.clone(),
            emulator_name: emulator_name.into(),
            dependencies,
            business_manifest: manifest,
            activity_scope,
            diagnostics,
            asset_dependencies,
            executor_request,
            spec,
        },
        pins: environment.pins,
        asset_pins: data.asset_pins,
        initial_report,
    })
}
