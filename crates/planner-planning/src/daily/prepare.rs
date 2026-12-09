use super::builder::{apply_failure_states, build_daily_plan_at_slot};
use super::*;
/// Account data is fetched once by the caller, then shared by every pure policy.
#[derive(Clone, Copy)]
pub struct PlayerSnapshot<'a> {
    pub cultivate: &'a Value,
    pub player_info: &'a Value,
}
/// Restrict preparation and source prefetch to the occurrence's frozen public identity.
pub fn restrict_activity(
    activity: &ActivityData,
    frozen: Option<&[PreparationActivityScope]>,
) -> ActivityData {
    let mut activity = activity.clone();
    if let Some(scope) = frozen {
        activity.side_stories.retain(|story| {
            scope.iter().any(|s| {
                s.key == story.key
                    && s.name == story.name
                    && s.available_from == story.window.starts_at
                    && s.available_until == story.window.ends_at
            })
        });
    }
    activity
}
pub struct FullDailyContext<'a> {
    pub previous_businesses: Option<&'a [AdmittedBusiness]>,
    pub frozen_activity_scope: Option<&'a [PreparationActivityScope]>,
    /// Caller-verified current-week evidence newer than the account snapshot.
    pub weekly_override: Option<&'a crate::annihilation::WeeklyProgress>,
    pub account: Option<PlayerSnapshot<'a>>,
    pub activity: &'a ActivityData,
    pub catalog: Option<&'a crate::catalog::GameCatalog>,
    pub processing_catalog: Option<&'a Value>,
    pub campaign_table: Option<&'a Value>,
    pub copilot: &'a crate::copilot::CopilotSnapshot,
    pub completed: &'a CompletedStages,
    pub normal_observations: &'a [crate::progress::NormalZoneCompletion],
    pub navigation: &'a BTreeMap<String, crate::shop::NavigationAssets>,
    pub shop_proofs: &'a BTreeMap<String, crate::shop::ShopProof>,
    pub navigation_status: &'a BTreeMap<String, crate::shop::NavigationStatus>,
    pub claim_rois: &'a BTreeMap<String, [u32; 4]>,
    pub pending: Option<&'a BTreeSet<String>>,
    pub manual_entry: Option<&'a str>,
    pub sss_auto: Option<&'a super::SssAutoInput>,
}
/// The same configured-task eligibility used by the pure builder and source preparation.
pub fn eligible_task_indices(
    schedule: &Schedule,
    now: i64,
    previous: Option<&[AdmittedBusiness]>,
    pending: Option<&BTreeSet<String>>,
) -> Result<BTreeSet<usize>> {
    if previous.is_some() && pending.is_none() {
        return Err(invalid(
            "retry requires an explicit admitted business selection",
        ));
    }
    let _ = local_time(now)?;
    Ok(schedule
        .tasks
        .iter()
        .enumerate()
        .filter(|(index, task)| {
            previous.is_none_or(|businesses| {
                businesses.iter().any(|business| {
                    matches!(business.kind, BusinessKind::Configured { task_index, .. } if task_index == *index)
                })
            }) && task.enabled
                && pending.is_none_or(|p| p.contains(&format!("task:{index}")))
        })
        .map(|(index, _)| index)
        .collect())
}
/// Compose account observations, automatic clearance, weekly quota, shop and
/// reward phases. Preparation failures remain attached to the affected business;
/// independent Award/Mall/base tasks can still be planned. No action is executed.
pub fn prepare_daily(
    schedule: &Schedule,
    now: i64,
    sources: &FrozenSources,
    input: FullDailyContext<'_>,
) -> Result<DailyPlan> {
    if input.previous_businesses.is_some() && input.pending.is_none() {
        return Err(invalid(
            "retry requires an explicit admitted business selection",
        ));
    }
    let eligible_indices =
        eligible_task_indices(schedule, now, input.previous_businesses, input.pending)?;
    let eligible = |index: usize, _: &planner_core::config::Task| eligible_indices.contains(&index);
    let ordinary = schedule
        .tasks
        .iter()
        .enumerate()
        .any(|(i, t)| eligible(i, t) && t.ordinary_fight());
    let fight_slot = sidestory_fight_slot(schedule, now, input.previous_businesses)?;
    let reward_retry = input
        .previous_businesses
        .into_iter()
        .flatten()
        .any(|business| {
            matches!(business.kind, BusinessKind::Reward { .. })
                && input.pending.is_some_and(|p| p.contains(&business.id))
        });
    let needs_sidestory = ordinary || (fight_slot.is_some() && reward_retry);
    let expert_annihilation = schedule.tasks.iter().enumerate().any(|(i, task)| {
        eligible(i, task) && task.annihilation() && task.strategy == Strategy::Expert
    });
    let activity = restrict_activity(input.activity, input.frozen_activity_scope);
    let active_sidestory = activity.active_side_stories(now).next().is_some();
    let (resolved, item_error) = if ordinary || (active_sidestory && expert_annihilation) {
        match crate::catalog::resolve_schedule_items(
            schedule,
            input
                .processing_catalog
                .and_then(|v| v.get("item_table"))
                .unwrap_or(&Value::Null),
        ) {
            Ok(resolved) => (resolved, None),
            Err(error) => (schedule.clone(), Some(error.to_string())),
        }
    } else {
        (schedule.clone(), None)
    };
    let schedule = &resolved;
    let expert_base =
        schedule.tasks.iter().enumerate().any(|(i, t)| {
            eligible(i, t) && t.task_type == "Infrast" && t.strategy == Strategy::Expert
        });
    let processing_needed = schedule.tasks.iter().enumerate().any(|(i, t)| {
        eligible(i, t)
            && t.processing
                .as_ref()
                .is_some_and(planner_core::config::Processing::is_active)
    });
    let annihilation_needed = schedule
        .tasks
        .iter()
        .enumerate()
        .any(|(i, t)| eligible(i, t) && t.annihilation());
    let (inventory, inventory_error) = match input
        .account
        .map(|a| Inventory::observe(a.cultivate))
        .transpose()
    {
        Ok(v) => (v, None),
        Err(e) => (None, Some(e.to_string())),
    };
    let (observation, observation_error) = if expert_base {
        match input
            .account
            .ok_or_else(|| invalid("account snapshot required for actual base observation"))
            .and_then(|a| crate::expert::observe_infrast(a.cultivate, a.player_info, now))
        {
            Ok(v) => (Some(v), None),
            Err(e) => (None, Some(e.to_string())),
        }
    } else {
        (None, None)
    };
    if input.weekly_override.is_some_and(|proof| {
        proof.total == 0
            || proof.current > proof.total
            || !(crate::annihilation::week_bounds(now).0..=now).contains(&proof.observed_at)
    }) {
        return Err(invalid("invalid current-week quota override"));
    }
    let weekly = input.weekly_override.cloned().or_else(|| {
        input
            .account
            .and_then(|a| crate::annihilation::observe_weekly_progress(a.player_info, now))
    });
    let mut failures = BTreeMap::new();
    for (index, task) in schedule.tasks.iter().enumerate() {
        if !eligible(index, task) {
            continue;
        }
        let error = if task.task_type == "Infrast" && task.strategy == Strategy::Expert {
            observation_error.as_deref()
        } else if task.ordinary_expert() && item_error.is_some() {
            item_error.as_deref()
        } else if task.ordinary_expert() && inventory.is_none() {
            Some(
                inventory_error
                    .as_deref()
                    .unwrap_or("account inventory required for Fight expert"),
            )
        } else {
            None
        };
        if let Some(reason) = error {
            let id = format!("task:{index}");
            failures.insert(
                id.clone(),
                BusinessFailure {
                    id,
                    kind: "preparation".into(),
                    reason: reason.into(),
                },
            );
        }
    }
    let mut diagnostics = vec![];
    let clearance_owners: Vec<_> = eligible_indices
        .iter()
        .filter(|index| schedule.tasks[**index].task_type == "Clearance")
        .map(|index| format!("task:{index}"))
        .collect();
    let mut clearance = None;
    if !clearance_owners.is_empty() && active_sidestory {
        let result: Result<Option<crate::clearance::PreparedClearance>> = (|| {
            let catalog = input
                .catalog
                .ok_or_else(|| invalid("活动推关需要已冻结的游戏目录"))?;
            if !crate::automatic::clearance_needed(catalog, &activity, input.completed, now)? {
                return Ok(None);
            }
            let account = input
                .account
                .ok_or_else(|| invalid("活动推关需要森空岛干员数据"))?;
            let owned =
                crate::copilot::observe_operator_roster(account.cultivate, account.player_info)?;
            let mut prepared = crate::automatic::prepare_automatic(
                input.copilot,
                catalog,
                &activity,
                &owned,
                input.completed,
                now,
            )?;
            prepared.plan.operator_roster = Some(owned);
            Ok(Some(prepared))
        })();
        match result {
            Ok(Some(p)) => {
                let reasons: Vec<_> = [
                    (true, "普通区缺少可用作业"),
                    (false, "EX 或 S 区缺少完整的可用作业集"),
                ]
                .into_iter()
                .filter_map(|(normal, message)| {
                    let stages: Vec<_> = p
                        .plan
                        .missing_copilots
                        .iter()
                        .filter(|job| !job.stage.1 && (job.region == "normal") == normal)
                        .map(|job| job.code.as_str())
                        .collect();
                    (!stages.is_empty()).then(|| format!("{message}（{}）。", stages.join("、")))
                })
                .collect();
                if !reasons.is_empty() {
                    diagnostics.push(PreparationDiagnostic {
                        kind: "copilot:missing".into(),
                        reason: reasons.concat(),
                        owners: clearance_owners.clone(),
                    });
                }
                clearance = Some(p);
            }
            Ok(None) => {}
            Err(error) => {
                let reason = error.to_string();
                for id in &clearance_owners {
                    failures.insert(
                        id.clone(),
                        BusinessFailure {
                            id: id.clone(),
                            kind: "preparation".into(),
                            reason: reason.clone(),
                        },
                    );
                }
                diagnostics.push(PreparationDiagnostic {
                    owners: clearance_owners.clone(),
                    kind: "clearance".into(),
                    reason,
                });
            }
        }
    }
    let activity_scope = input
        .frozen_activity_scope
        .map(<[_]>::to_vec)
        .unwrap_or_else(|| {
            activity
                .active_side_stories(now)
                .filter(|_| needs_sidestory || annihilation_needed || !clearance_owners.is_empty())
                .map(|story| PreparationActivityScope {
                    key: story.key.clone(),
                    name: story.name.clone(),
                    available_from: story.window.starts_at,
                    available_until: story.window.ends_at,
                    activity_ids: input
                        .catalog
                        .and_then(|catalog| catalog.activity_table["basicInfo"].as_object())
                        .into_iter()
                        .flat_map(|table| table.values())
                        .filter(|row| {
                            crate::catalog::matches_story(row, story)
                                && row["startTime"].as_i64().is_some_and(|start| start <= now)
                                && row["endTime"].as_i64().is_some_and(|end| now <= end)
                        })
                        .filter_map(|row| row["id"].as_str().map(str::to_owned))
                        .collect(),
                })
                .collect()
        });
    let mut shops = if (needs_sidestory || expert_annihilation) && active_sidestory {
        match input
            .catalog
            .ok_or_else(|| invalid("frozen game catalog required for activity shops/rewards"))
            .and_then(|catalog| {
                crate::shop::prepare_shop_context(
                    catalog,
                    &activity,
                    now,
                    schedule,
                    crate::shop::ShopInputs {
                        navigation: input.navigation,
                        completed: input.completed,
                        proofs: input.shop_proofs,
                        navigation_status: input.navigation_status,
                        claim_rois: input.claim_rois,
                        inventory: inventory.as_ref(),
                    },
                )
            }) {
            Ok(plans) => plans,
            Err(e) => {
                diagnostics.push(PreparationDiagnostic {
                    owners: vec![],
                    kind: "shops".into(),
                    reason: e.to_string(),
                });
                vec![]
            }
        }
    } else {
        vec![]
    };
    shops.retain(|shop| {
        activity_scope.iter().any(|scope| {
            scope.key == shop.key
                && (scope.activity_ids.is_empty() || scope.activity_ids.contains(&shop.activity_id))
        })
    });
    let mut processing = None;
    let mut processing_error = None;
    if processing_needed {
        let result = (|| {
            let catalog = input
                .processing_catalog
                .ok_or_else(|| invalid("frozen workshop catalog required"))?;
            let commit = crate::text(catalog, "commit")?;
            if input.catalog.is_some_and(|c| c.commit != commit) {
                return Err(invalid(
                    "workshop and stage catalogs must share the same frozen commit",
                ));
            }
            let inventory = inventory.as_ref().ok_or_else(|| {
                invalid(
                    inventory_error
                        .as_deref()
                        .unwrap_or("workshop inventory required"),
                )
            })?;
            let roster = input
                .account
                .map(|a| crate::copilot::observe_operator_roster(a.cultivate, a.player_info))
                .transpose()?;
            Ok((catalog, commit, inventory, roster))
        })();
        match result {
            Ok((catalog, commit, inv, roster)) => processing = Some((catalog, commit, inv, roster)),
            Err(e) => processing_error = Some(e.to_string()),
        }
    }
    let rescue_needed = annihilation_needed
        && schedule.tasks.iter().enumerate().any(|(i, t)| {
            eligible(i, t)
                && t.annihilation()
                && (t.strategy != Strategy::Expert
                    || crate::annihilation::decide_annihilation(now, &shops, weekly.as_ref()).run)
        });
    let rescue = if rescue_needed {
        let result = (|| {
            let catalog = input
                .catalog
                .ok_or_else(|| invalid("frozen stage catalog required for annihilation rescue"))?;
            let campaign = input
                .campaign_table
                .ok_or_else(|| invalid("frozen campaign rotation table required"))?;
            let account = input.account.ok_or_else(|| {
                invalid("owned operator snapshot required for annihilation rescue")
            })?;
            crate::rescue::prepare_context(
                catalog,
                campaign,
                account.cultivate,
                account.player_info,
                now,
            )
        })();
        match result {
            Ok(context) => Some(context),
            Err(e) => {
                diagnostics.push(PreparationDiagnostic {
                    owners: schedule
                        .tasks
                        .iter()
                        .enumerate()
                        .filter(|(i, t)| eligible(*i, t) && t.annihilation())
                        .map(|(i, _)| format!("task:{i}"))
                        .collect(),
                    kind: "annihilation:rescue".into(),
                    reason: e.to_string(),
                });
                None
            }
        }
    } else {
        None
    };
    let processing_context =
        processing
            .as_ref()
            .map(|(catalog, commit, inv, roster)| ProcessingContext {
                catalog,
                catalog_commit: commit,
                inventory: inv,
                roster: roster.as_ref(),
            });
    let sss_roster = input
        .account
        .and_then(|account| {
            schedule
                .tasks
                .iter()
                .enumerate()
                .any(|(index, task)| {
                    eligible(index, task)
                        && (task.sss_formation().is_some()
                            || (task.task_type == "SSSCopilot" && task.file.is_none()))
                })
                .then(|| {
                    crate::copilot::observe_operator_roster(account.cultivate, account.player_info)
                })
        })
        .transpose();
    let mut plan = build_daily_plan_at_slot(
        schedule,
        now,
        sources,
        DailyInputs {
            observation: observation.as_ref(),
            activity: Some(&activity),
            inventory: inventory.as_ref(),
            pending: input.pending,
            manual_entry: input.manual_entry,
            processing: processing_context,
            weekly_progress: weekly.as_ref(),
            clearance: clearance.as_ref(),
            shops: &shops,
            catalog: input.catalog,
            completed: Some(input.completed),
            normal_observations: input.normal_observations,
            annihilation_rescue: rescue.as_ref(),
            preparation_failures: &failures,
            processing_failure: processing_error.as_deref(),
            sss_roster: sss_roster.as_ref().ok().and_then(Option::as_ref),
            sss_auto: input.sss_auto,
        },
        fight_slot,
    )?;
    plan.activity_scope = activity_scope;
    // Catalog identities remain admitted when their navigation preparation fails.
    for scope in &plan.activity_scope {
        for activity_id in &scope.activity_ids {
            let id = format!("reward:{activity_id}");
            if !needs_sidestory
                || input.pending.is_some_and(|p| !p.contains(&id))
                || plan.businesses.iter().any(|b| b.id == id)
            {
                continue;
            }
            let state = if now >= scope.available_until {
                PreparedState::Skipped {
                    reason: "activity_expired".into(),
                }
            } else {
                PreparedState::Failed {
                    reason: "reward_preparation_unavailable".into(),
                }
            };
            plan.businesses.push(AdmittedBusiness {
                id,
                kind: BusinessKind::Reward {
                    fight_task_index: fight_slot,
                    activity_id: activity_id.clone(),
                },
                scope: BusinessScope::Occurrence,
                state,
                dependencies: vec![],
            });
        }
    }
    for diagnostic in &mut diagnostics {
        if diagnostic.kind == "shops" {
            diagnostic.owners = plan
                .activity_scope
                .iter()
                .flat_map(|s| &s.activity_ids)
                .map(|id| format!("reward:{id}"))
                .filter(|id| input.pending.is_none_or(|p| p.contains(id)))
                .collect();
        }
        if diagnostic.kind == "shops" {
            for owner in &diagnostic.owners {
                if !plan.businesses.iter().any(|b| &b.id == owner)
                    && let Some(previous) = input
                        .previous_businesses
                        .and_then(|bs| bs.iter().find(|b| &b.id == owner))
                {
                    plan.businesses.push(previous.clone());
                }
                if plan
                    .businesses
                    .iter()
                    .any(|b| &b.id == owner && matches!(b.state, PreparedState::Skipped { .. }))
                {
                    continue;
                }
                plan.failures.push(BusinessFailure {
                    id: owner.clone(),
                    kind: "preparation".into(),
                    reason: diagnostic.reason.clone(),
                });
            }
        }
    }
    if let Some(previous) = input.previous_businesses {
        for business in previous {
            if !business.selectable()
                || input.pending.is_some_and(|p| !p.contains(&business.id))
                || plan.businesses.iter().any(|b| b.id == business.id)
            {
                continue;
            }
            if let BusinessKind::Reward { activity_id, .. } = &business.kind {
                let expired = plan.activity_scope.iter().any(|scope| {
                    scope.activity_ids.contains(activity_id) && now >= scope.available_until
                });
                let mut business = business.clone();
                business.dependencies.clear();
                business.state = if !expired && fight_slot.is_none() {
                    PreparedState::Skipped {
                        reason: "sidestory_fight_not_applicable".into(),
                    }
                } else if expired {
                    PreparedState::Skipped {
                        reason: "activity_expired".into(),
                    }
                } else {
                    PreparedState::Failed {
                        reason: "reward_preparation_unavailable".into(),
                    }
                };
                plan.businesses.push(business);
            }
        }
    }
    plan.diagnostics.extend(diagnostics);
    apply_failure_states(&mut plan);
    Ok(plan)
}
