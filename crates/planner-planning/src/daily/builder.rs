use super::*;
pub(super) fn merge_nodes(
    into: &mut BTreeMap<String, Value>,
    nodes: &BTreeMap<String, Value>,
) -> Result<()> {
    for (name, node) in nodes {
        if !name.strip_prefix("Planner@").is_some_and(|s| {
            !s.is_empty()
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'@' | b'-'))
        }) || !node.is_object()
        {
            return Err(invalid("private resource task namespace or node"));
        }
        if into.get(name).is_some_and(|old| old != node) {
            return Err(invalid(format!("conflicting private task {name}")));
        }
        into.insert(name.clone(), node.clone());
    }
    Ok(())
}
pub(super) fn put_attachment(
    into: &mut BTreeMap<String, Attachment>,
    name: String,
    value: Attachment,
) -> Result<()> {
    if into.contains_key(&name) {
        return Err(invalid(format!("conflicting frozen attachment {name}")));
    }
    into.insert(name, value);
    Ok(())
}
/// The final ordinary Fight owns the receipt check if no after-Fight phase ran.
pub fn sidestory_fight_slot(
    schedule: &Schedule,
    now: i64,
    previous: Option<&[AdmittedBusiness]>,
) -> Result<Option<usize>> {
    let _ = local_time(now)?;
    Ok(schedule
        .tasks
        .iter()
        .enumerate()
        .rfind(|(index, task)| {
            let admitted = match previous {
                Some(entries) => entries.iter().any(|entry| {
                    matches!(entry.kind, BusinessKind::Configured { task_index, .. } if task_index == *index)
                }),
                None => true,
            };
            admitted && task.enabled && task.ordinary_fight()
        })
        .map(|(index, _)| index))
}
/// Freeze configured daily tasks and expert base/farming/processing phases.
/// Caller supplies all external observations and file bytes. Automatic activity
/// clearance/shop/reward planners are composed by the higher-level coordinator.
pub fn build_daily_plan(
    schedule: &Schedule,
    now: i64,
    sources: &FrozenSources,
    input: DailyInputs<'_>,
) -> Result<DailyPlan> {
    let slot = sidestory_fight_slot(schedule, now, None)?;
    build_daily_plan_at_slot(schedule, now, sources, input, slot)
}
pub(super) fn build_daily_plan_at_slot(
    schedule: &Schedule,
    now: i64,
    sources: &FrozenSources,
    input: DailyInputs<'_>,
    fight_slot: Option<usize>,
) -> Result<DailyPlan> {
    let shops = if fight_slot.is_some() {
        input.shops
    } else {
        &[]
    };
    let mut after_fight_slot = None;
    let _ = local_time(now)?;
    let mut plan = DailyPlan {
        normal_zone_completions: vec![],
        businesses: vec![],
        diagnostics: vec![],
        activity_scope: vec![],
        tasks: vec![],
        options: schedule.options.clone(),
        core: schedule.core.clone(),
        client_type: schedule.client_type.clone(),
        attachments: BTreeMap::new(),
        resource_tasks: BTreeMap::new(),
        resource_images: BTreeMap::new(),
        decisions: vec![],
        farming: vec![],
        farming_continuations: BTreeMap::new(),
        processing: vec![],
        sss: vec![],
        orundum: None,
        processing_preparation_failed: false,
        failures: vec![],
        evidence_required: vec![],
        annihilation: None,
        annihilation_rescue: None,
        clearance: None,
        shops: vec![],
        shop_contexts: shops.to_vec(),
        shop_medicine: BTreeMap::new(),
    };
    for (index, task) in schedule.tasks.iter().enumerate() {
        if fight_slot.is_some_and(|slot| index == slot + 1) {
            after_fight_slot = Some(plan.tasks.len());
        }
        let id = format!("task:{index}");
        if input.pending.is_some_and(|p| !p.contains(&id)) {
            continue;
        }
        let applicable = task.enabled;
        if !applicable && input.pending.is_none() {
            continue;
        }
        plan.businesses.push(AdmittedBusiness {
            id: id.clone(),
            kind: BusinessKind::Configured {
                task_index: index,
                task_type: task.task_type.clone(),
            },
            scope: BusinessScope::Occurrence,
            state: if applicable {
                PreparedState::Ready
            } else {
                PreparedState::Skipped {
                    reason: "task_not_applicable".into(),
                }
            },
            dependencies: vec![],
        });
        if !applicable {
            continue;
        }
        if let Some(failure) = input.preparation_failures.get(&id) {
            plan.failures.push(failure.clone());
            continue;
        }
        let name = task.task_type.clone();
        let expert_base = task.task_type == "Infrast" && task.strategy == Strategy::Expert;
        let ordinary_fight = task.ordinary_fight();
        if plan.orundum.is_some() && expert_base {
            plan.failures.push(BusinessFailure {
                id,
                kind: "preparation".into(),
                reason: "fresh_observation_required".into(),
            });
            continue;
        }
        if task.task_type == "Clearance" {
            let Some(prepared) = input.clearance.filter(|_| plan.clearance.is_none()) else {
                let reason = if input
                    .activity
                    .is_some_and(|activity| activity.active_side_stories(now).next().is_some())
                {
                    "当前开放的活动关卡已完成，无需首通或补三星"
                } else {
                    "当前没有开放中的 SideStory 活动"
                };
                plan.businesses.last_mut().unwrap().state = PreparedState::Skipped {
                    reason: reason.into(),
                };
                continue;
            };
            let mut clearance = prepared.plan.clone();
            clearance.before_task = Some(plan.tasks.len());
            for target in &clearance.targets {
                match target.kind {
                    crate::clearance::TargetKind::Battle => {
                        plan.evidence_required
                            .push(EvidenceRequirement::BattleSettlement {
                                activity_id: clearance.activity_id.clone(),
                                script_id: target.target.script_id,
                                script_stage_id: target.script_stage_id.clone(),
                                game_stage_id: target.target.game_stage_id.clone(),
                                is_raid: target.target.is_raid,
                                filename: target
                                    .filename
                                    .clone()
                                    .ok_or_else(|| invalid("battle target has no frozen script"))?,
                            })
                    }
                    crate::clearance::TargetKind::TailStory => {
                        plan.evidence_required
                            .push(EvidenceRequirement::StoryViewing {
                                activity_id: clearance.activity_id.clone(),
                                stage_id: target.target.stage_id.clone(),
                                navigation: target.navigation.clone(),
                            })
                    }
                    crate::clearance::TargetKind::MissingTutorial => {
                        plan.evidence_required
                            .push(EvidenceRequirement::TutorialBarrier {
                                activity_id: clearance.activity_id.clone(),
                                stage_id: target.target.stage_id.clone(),
                            })
                    }
                    crate::clearance::TargetKind::RaidProbe
                    | crate::clearance::TargetKind::ReopenProxy
                    | crate::clearance::TargetKind::ReopenRaid => {}
                }
            }
            plan.clearance = Some(clearance);
            for (name, value) in &prepared.attachments {
                put_attachment(
                    &mut plan.attachments,
                    name.clone(),
                    Attachment::Json(value.clone()),
                )?;
            }
            merge_nodes(&mut plan.resource_tasks, &prepared.resource_tasks)?;
            plan.tasks.push(CoreTask {
                business_id: id,
                name,
                task_type: task.task_type.clone(),
                params: task.params.clone(),
            });
            continue;
        }
        if task.annihilation() && task.strategy == Strategy::Expert {
            let decision =
                crate::annihilation::decide_annihilation(now, input.shops, input.weekly_progress);
            let skip = if decision.completed {
                Some("weekly_annihilation_not_needed")
            } else if decision.deferred_until.is_some() {
                Some("annihilation_deferred_for_activity")
            } else {
                None
            };
            plan.annihilation = Some(decision);
            if let Some(reason) = skip {
                plan.businesses.last_mut().unwrap().state = PreparedState::Skipped {
                    reason: reason.into(),
                };
                continue;
            }
        }
        let processing_result =
            if let Some(config) = task.processing.as_ref().filter(|p| p.is_active()) {
                if let Some(error) = input.processing_failure {
                    Err(invalid(error))
                } else {
                    input
                        .processing
                        .as_ref()
                        .ok_or_else(|| invalid("frozen processing catalog/inventory missing"))
                        .and_then(|context| {
                            processing::processing_phase(
                                &schedule.inventory,
                                &config.strategy,
                                config.nine_colored_deer.as_ref(),
                                context.catalog,
                                context.catalog_commit,
                                context.inventory,
                                context.roster,
                                index,
                            )
                        })
                        .map(Some)
                }
            } else {
                Ok(None)
            };
        let processing_failed = processing_result.is_err();
        let mut params = task.params.clone();
        if task.ordinary_expert() {
            let policy = FarmingPolicy {
                task_name: name.clone(),
                garbage_activities: input
                    .shops
                    .iter()
                    .filter(|s| s.garbage)
                    .map(|s| s.key.clone())
                    .collect(),
                priority: task
                    .priority
                    .clone()
                    .ok_or_else(|| invalid("frozen expert Fight priority missing"))?,
                chip_targets: schedule.inventory.chips.0.clone(),
                purchase_certificate_target: schedule.inventory.purchase_certificates,
                lmd_target: schedule.inventory.lmd,
                skill_summary_targets: schedule.inventory.skill_summaries,
                material_targets: schedule.inventory.materials.clone(),
                material_stages: task
                    .material_stages
                    .as_ref()
                    .ok_or_else(|| invalid("frozen expert Fight material_stages missing"))?
                    .0
                    .clone(),
                fallback_stages: task
                    .fallback_stages
                    .clone()
                    .ok_or_else(|| invalid("frozen expert Fight fallback stages missing"))?,
            };
            let activity = input
                .activity
                .ok_or_else(|| invalid("activity snapshot missing"))?;
            let inventory = input
                .inventory
                .ok_or_else(|| invalid("inventory missing for Fight expert"))?;
            let baseline_medicine = task.params.get("medicine").cloned();
            let mut farming = FarmingContinuation {
                activity: activity.clone(),
                inventory: inventory.clone(),
                access: input
                    .catalog
                    .and_then(|catalog| FarmingAccess::for_story(catalog, activity, &policy, now)),
                known_completed: BTreeSet::new(),
                policy,
                baseline_medicine,
            };
            if let Some(activity_id) = farming.activity_id() {
                let mut known = input
                    .completed
                    .and_then(|completed| completed.get(activity_id))
                    .cloned()
                    .unwrap_or_default();
                // Skland can verify access to a rerun stage without proving a repeat victory.
                known.extend(
                    input
                        .normal_observations
                        .iter()
                        .filter(|observation| observation.activity_id == activity_id)
                        .flat_map(|observation| {
                            observation.stage_ids.iter().cloned().map(|id| (id, false))
                        }),
                );
                farming.known_completed = known;
                match farming.select(now, None) {
                    Ok(decision) => {
                        params.insert("stage".into(), json!(decision.stage));
                        plan.farming.push(decision);
                    }
                    Err(crate::Error::FallbackUnavailable) => {}
                    Err(error) => return Err(error),
                }
                plan.farming_continuations.insert(id.clone(), farming);
            } else {
                let decision = farming.select(now, None)?;
                params.insert("stage".into(), json!(decision.stage));
                let stage = schedule
                    .core
                    .get("Fight", "stage")
                    .map_or(Some(decision.stage.as_str()), Value::as_str);
                match decision.medicine_policy(activity, shops, stage, now) {
                    Some((activity, crate::shop::ActivityMedicine::OneAtATime)) => {
                        plan.shop_medicine.insert(id.clone(), activity.into());
                        params.insert("medicine".into(), json!(0));
                    }
                    Some((_, crate::shop::ActivityMedicine::Unlimited)) => {
                        params.insert("medicine".into(), json!(i32::MAX));
                    }
                    None => {}
                }
                if let Some((item, deficit)) = decision.drop_goal(shops, now)
                    && schedule.core.get("Fight", "stage").is_none()
                    && schedule.core.get("Fight", "drops").is_none()
                    && !params.contains_key("drops")
                {
                    params.insert("drops".into(), json!({item: deficit}));
                    let times = schedule
                        .core
                        .get("Fight", "times")
                        .or_else(|| params.get("times"));
                    if times.is_none_or(|times| times.as_i64() == Some(i64::from(i32::MAX))) {
                        plan.farming_continuations.insert(id.clone(), farming);
                    }
                }
                plan.farming.push(decision);
            }
        }
        let decision = if expert_base {
            let obs = input
                .observation
                .ok_or_else(|| invalid("actual base and inventory observation missing"))?;
            let inventory_policy = schedule
                .infrast_inventory
                .as_ref()
                .ok_or_else(|| invalid("frozen expert Infrast inventory policy missing"))?;
            let manual_entry = input
                .manual_entry
                .filter(|_| !processing_failed && plan.orundum.is_none());
            let decision = if let Some(intent_id) = manual_entry {
                match enter_orundum(
                    obs,
                    task.files
                        .get("orundum")
                        .ok_or_else(|| invalid("orundum native file missing"))?
                        .clone(),
                    inventory_policy,
                ) {
                    Ok(decision) => decision,
                    Err(crate::Error::Data(reason)) if reason.starts_with("orundum_entry_") => {
                        plan.failures.push(BusinessFailure {
                            id: id.clone(),
                            kind: "orundum_entry".into(),
                            reason: format!("orundum_entry_rejected:{}:{reason}", intent_id),
                        });
                        continue;
                    }
                    Err(error) => return Err(error),
                }
            } else {
                decide_infrast(obs, &task.files, inventory_policy)?
            };
            if let Some(recipe) = decision.recipe {
                if manual_entry.is_some() || Some(recipe) != obs.recipe {
                    params.insert(
                        "planner_shard_recipe".into(),
                        serde_json::to_value(recipe).unwrap(),
                    );
                }
                // Native replenishment uses the current recipe when no change is needed.
                params.insert("replenish".into(), json!(true));
            }
            Some(decision)
        } else {
            None
        };
        let source = decision.as_ref().map(|d| &d.file).or(task.file.as_ref());
        if let Some(source) = source {
            if task.task_type == "Infrast" {
                let intent = input
                    .manual_entry
                    .filter(|_| expert_base && !processing_failed && plan.orundum.is_none());
                let selected = (|| -> Result<_> {
                    if params.contains_key("planner_shard_recipe")
                        && !schedule
                            .core
                            .get("Infrast", "facility")
                            .or_else(|| params.get("facility"))
                            .and_then(Value::as_array)
                            .is_some_and(|rooms| rooms.iter().any(|room| room == "Mfg"))
                    {
                        return Err(invalid("切换源石碎片配方需要启用制造站 Mfg"));
                    }
                    if let Some(reason) = sources.invalid_plans.get(source) {
                        return Err(invalid(reason));
                    }
                    let content = sources.document(source)?;
                    let explicit = match task.plan_index {
                        Some(PlanIndex::Index(index)) => Some(index),
                        _ => None,
                    };
                    let index = select_plan(content, now, explicit)?;
                    let targets = intent
                        .map(|_| production_targets(content, index))
                        .transpose()?;
                    Ok((index, targets))
                })();
                let (selected, targets) = match selected {
                    Ok(selected) => selected,
                    Err(error) => {
                        let reason =
                            format!("跳过基建，无法使用排班文件 {}：{error}", source.display());
                        plan.businesses.last_mut().unwrap().state = PreparedState::Skipped {
                            reason: reason.clone(),
                        };
                        plan.diagnostics.push(PreparationDiagnostic {
                            kind: "infrast_plan".into(),
                            reason,
                            owners: vec![id],
                        });
                        continue;
                    }
                };
                if params.get("mode").is_some_and(|v| {
                    v.as_i64() != Some(planner_core::maa_task::CUSTOM_INFRAST_MODE)
                }) {
                    return Err(invalid("native Infrast mode must be 10000"));
                }
                params.insert("plan_index".into(), json!(selected));
                if let (Some(intent), Some(targets)) = (intent, targets) {
                    let evidence = targets
                        .iter()
                        .map(|t| (format!("{}:{}", t.facility, t.index), t.product.clone()))
                        .collect();
                    plan.evidence_required
                        .push(EvidenceRequirement::ProductionApplied {
                            business_id: id.clone(),
                            targets: evidence,
                            observation_after: now,
                        });
                    plan.orundum = Some(OrundumIntent {
                        recipe: decision.as_ref().and_then(|d| d.recipe),
                        intent_id: intent.into(),
                        business_id: id.clone(),
                        targets,
                    });
                }
            }
            let document = sources.document(source)?;
            let content = if let Some(candidates) = task.sss_formation() {
                let prepared = (|| -> Result<_> {
                    if schedule
                        .core
                        .get("SSSCopilot", "loop_times")
                        .is_some_and(|v| v.as_u64() != Some(1))
                    {
                        return Err(invalid("自动编队的保全任务每次仅运行一轮"));
                    }
                    let namespace = format!("Planner@SSS{index}");
                    let graph = crate::sss::navigation(document, &namespace)?;
                    let selection = input
                        .sss_roster
                        .ok_or_else(|| invalid("保全编队需要森空岛干员数据"))
                        .and_then(|roster| {
                            crate::sss::select_operators(document, candidates, roster)
                        });
                    let (job, operators, selection_error) = match selection {
                        Ok((job, operators)) => (job, operators, None),
                        Err(error) => (document.clone(), Vec::new(), Some(error.to_string())),
                    };
                    Ok((
                        job,
                        graph,
                        crate::sss::Formation {
                            business_id: id.clone(),
                            namespace,
                            operators,
                            equipment_b: crate::sss::equipment(document)?,
                            selection_error,
                            filename: None,
                            season_id: None,
                            tower_id: None,
                            emergency: false,
                            proxy: false,
                            proxy_runs: 0,
                            claim_missions: false,
                        },
                    ))
                })();
                match prepared {
                    Ok((job, graph, formation)) => {
                        merge_nodes(&mut plan.resource_tasks, &graph)?;
                        plan.sss.push(formation);
                        job
                    }
                    Err(error) => {
                        plan.failures.push(BusinessFailure {
                            id,
                            kind: "preparation".into(),
                            reason: error.to_string(),
                        });
                        continue;
                    }
                }
            } else {
                document.clone()
            };
            object(&content)?;
            let filename = format!("task-{index}.json");
            put_attachment(
                &mut plan.attachments,
                filename.clone(),
                Attachment::Json(content),
            )?;
            params.insert("filename".into(), json!(format!("@file:{filename}")));
        } else if task.task_type == "SSSCopilot" {
            let Some(auto) = input.sss_auto else {
                if task.strategy == Strategy::Expert {
                    plan.businesses.last_mut().unwrap().state = PreparedState::Skipped {
                        reason: "sss_unavailable".into(),
                    };
                } else {
                    plan.failures.push(BusinessFailure {
                        id,
                        kind: "preparation".into(),
                        reason: "自动保全需要森空岛与当期保全数据".into(),
                    });
                }
                continue;
            };
            if auto.pending_slots.is_empty() && auto.reward_complete {
                plan.businesses.last_mut().unwrap().state = PreparedState::Skipped {
                    reason: "sss_already_complete".into(),
                };
                continue;
            }
            if schedule
                .core
                .get("SSSCopilot", "loop_times")
                .is_some_and(|v| v.as_u64() != Some(1))
            {
                plan.failures.push(BusinessFailure {
                    id,
                    kind: "preparation".into(),
                    reason: "自动编队的保全任务每次仅运行一轮".into(),
                });
                continue;
            }
            let candidates = crate::sss::merged_tool_men(task.sss_tool_men.as_ref());
            let season_id = auto.season.as_ref().map(|s| s.season_id.clone());
            let mut prepared_any = false;
            let mut prep_err: Option<String> = None;
            let mut staged_files: BTreeMap<String, String> = BTreeMap::new();

            for (slot_idx, slot) in auto.pending_slots.iter().enumerate() {
                let namespace = format!("Planner@SSS{index}_{slot_idx}");
                if let Some(document) = &slot.copilot_document {
                    let prepared = (|| -> Result<_> {
                        let graph = crate::sss::navigation(document, &namespace)?;
                        let selection = input
                            .sss_roster
                            .ok_or_else(|| invalid("保全编队需要森空岛干员数据"))
                            .and_then(|roster| {
                                crate::sss::select_operators(document, &candidates, roster)
                            });
                        let (job, operators, selection_error) = match selection {
                            Ok((job, operators)) => (job, operators, None),
                            Err(error) => (document.clone(), Vec::new(), Some(error.to_string())),
                        };
                        let eq = crate::sss::equipment(document)?;
                        Ok((job, graph, operators, eq, selection_error))
                    })();
                    match prepared {
                        Ok((job, graph, operators, equipment_b, selection_error)) => {
                            let file_ref = if let Some(existing) = staged_files.get(&slot.tower_id)
                            {
                                existing.clone()
                            } else {
                                object(&job)?;
                                let fname = format!("task-{index}-slot-{slot_idx}.json");
                                put_attachment(
                                    &mut plan.attachments,
                                    fname.clone(),
                                    Attachment::Json(job),
                                )?;
                                let r = format!("@file:{fname}");
                                staged_files.insert(slot.tower_id.clone(), r.clone());
                                r
                            };
                            let formation = crate::sss::Formation {
                                business_id: id.clone(),
                                namespace,
                                operators,
                                equipment_b,
                                selection_error,
                                filename: Some(file_ref.clone()),
                                season_id: season_id.clone(),
                                tower_id: Some(slot.tower_id.clone()),
                                emergency: slot.emergency,
                                proxy: false,
                                proxy_runs: 0,
                                claim_missions: true,
                            };
                            merge_nodes(&mut plan.resource_tasks, &graph)?;
                            plan.sss.push(formation);
                            if !params.contains_key("filename") {
                                params.insert("filename".into(), json!(file_ref));
                            }
                            prepared_any = true;
                        }
                        Err(error) => {
                            prep_err = Some(error.to_string());
                            break;
                        }
                    }
                } else {
                    // No copilot found for this map: still allow live 6/6 backfill check;
                    // if it turns out uncleared, execution surfaces selection_error cleanly.
                    match crate::sss::proxy_navigation(&slot.stage_name, &namespace) {
                        Ok(graph) => {
                            merge_nodes(&mut plan.resource_tasks, &graph)?;
                            plan.sss.push(crate::sss::Formation {
                                business_id: id.clone(),
                                namespace,
                                operators: Vec::new(),
                                equipment_b: [false; 8],
                                selection_error: Some(format!(
                                    "未找到适合当前账号的保全作业（{}）",
                                    slot.stage_name
                                )),
                                filename: None,
                                season_id: season_id.clone(),
                                tower_id: Some(slot.tower_id.clone()),
                                emergency: slot.emergency,
                                proxy: false,
                                proxy_runs: 0,
                                claim_missions: true,
                            });
                            prepared_any = true;
                        }
                        Err(error) => {
                            prep_err = Some(error.to_string());
                            break;
                        }
                    }
                }
            }

            if let Some(reason) = prep_err {
                plan.failures.push(BusinessFailure {
                    id,
                    kind: "preparation".into(),
                    reason,
                });
                continue;
            }

            // Prepare small-cycle PRTS proxy fallback when rewards are not yet complete.
            // Note: Execution will ONLY run this if zero SSSCopilot battles were triggered above.
            if !auto.reward_complete && auto.proxy_runs > 0 {
                if let Some((tower_id, stage)) = &auto.proxy_target {
                    let namespace = format!("Planner@SSS{index}_proxy");
                    match crate::sss::proxy_navigation(stage, &namespace) {
                        Ok(graph) => {
                            merge_nodes(&mut plan.resource_tasks, &graph)?;
                            plan.sss.push(crate::sss::Formation {
                                business_id: id.clone(),
                                namespace,
                                operators: Vec::new(),
                                equipment_b: [false; 8],
                                selection_error: None,
                                filename: None,
                                season_id: season_id.clone(),
                                tower_id: Some(tower_id.clone()),
                                emergency: true,
                                proxy: true,
                                proxy_runs: auto.proxy_runs,
                                claim_missions: true,
                            });
                            prepared_any = true;
                        }
                        Err(error) => {
                            plan.failures.push(BusinessFailure {
                                id,
                                kind: "preparation".into(),
                                reason: error.to_string(),
                            });
                            continue;
                        }
                    }
                } else if !prepared_any {
                    plan.failures.push(BusinessFailure {
                        id,
                        kind: "preparation".into(),
                        reason: "全权委托保全缺少当前地图名称".into(),
                    });
                    continue;
                }
            }

            if !prepared_any {
                let reason = if !auto.reward_complete && auto.proxy_runs == 0 {
                    "sss_proxy_shortage_cooldown"
                } else {
                    "sss_already_complete"
                };
                plan.businesses.last_mut().unwrap().state = PreparedState::Skipped {
                    reason: reason.into(),
                };
                continue;
            }
        }
        if let Some(decision) = decision {
            plan.decisions.push(decision);
        }
        let prepared_processing = match processing_result {
            Ok(prepared) => prepared,
            Err(error) => {
                plan.processing_preparation_failed = true;
                let reason = error.to_string();
                plan.diagnostics.push(PreparationDiagnostic {
                    kind: "processing".into(),
                    reason: reason.clone(),
                    owners: vec![id.clone()],
                });
                plan.failures.push(BusinessFailure {
                    id: id.clone(),
                    kind: "preparation".into(),
                    reason,
                });
                None
            }
        };
        if let Some(prepared) = prepared_processing {
            let mut phase = prepared.phase.clone();
            phase.before_task = plan.tasks.len();
            plan.processing.push(phase);
            for (name, value) in &prepared.attachments {
                put_attachment(
                    &mut plan.attachments,
                    name.clone(),
                    Attachment::Json(value.clone()),
                )?;
            }
            merge_nodes(&mut plan.resource_tasks, &prepared.resource_tasks)?;
        }
        plan.evidence_required
            .push(EvidenceRequirement::TaskOutcome {
                business_id: id.clone(),
                task_type: task.task_type.clone(),
            });
        if task.task_type == "StrongholdProtocol" {
            merge_nodes(&mut plan.resource_tasks, &crate::stronghold::navigation())?;
        }
        plan.tasks.push(CoreTask {
            business_id: id,
            name,
            task_type: task.task_type.clone(),
            params,
        });
        if ordinary_fight {
            for shop in shops {
                if let Some((phase, nodes)) =
                    crate::shop::phase(shop, plan.tasks.len() - 1, plan.shops.len())?
                {
                    merge_nodes(&mut plan.resource_tasks, &nodes)?;
                    plan.evidence_required
                        .push(EvidenceRequirement::ShopCompletion {
                            activity_id: phase.plan.activity_id.clone(),
                            fingerprint: phase.plan.fingerprint.clone(),
                            navigation: phase.navigation.clone(),
                        });
                    plan.shops.push(phase);
                }
            }
        }
    }
    for shop in shops {
        for (name, bytes) in &shop.navigation_assets.images {
            validate_png(bytes)?;
            let filename = format!("image-{}.png", hex::encode(Sha256::digest(bytes)));
            let reference = format!("@file:{filename}");
            if plan
                .resource_images
                .get(name)
                .is_some_and(|old| old != &reference)
            {
                return Err(invalid("activity navigation image conflict"));
            }
            plan.resource_images.insert(name.clone(), reference);
            plan.attachments
                .entry(filename)
                .or_insert_with(|| Attachment::Png(bytes.clone()));
        }
    }
    let position = after_fight_slot.unwrap_or(plan.tasks.len());
    let mut rewards = Vec::new();
    let mut reward_index = 0;
    for shop in shops {
        let id = format!("reward:{}", shop.activity_id);
        let track_receipt = input.pending.is_none_or(|pending| pending.contains(&id));
        let follow_fight = plan
            .shops
            .iter()
            .any(|phase| phase.plan.activity_id == shop.activity_id);
        if !track_receipt && !follow_fight {
            continue;
        }
        if track_receipt {
            plan.businesses.push(AdmittedBusiness {
                id: id.clone(),
                kind: BusinessKind::Reward {
                    fight_task_index: fight_slot,
                    activity_id: shop.activity_id.clone(),
                },
                scope: BusinessScope::Occurrence,
                state: PreparedState::Ready,
                dependencies: vec![],
            });
        }
        if !shop
            .navigation_assets
            .entries
            .get("missions")
            .is_some_and(|v| !v.is_empty())
        {
            if track_receipt {
                plan.failures.push(BusinessFailure {
                    id,
                    kind: "preparation".into(),
                    reason: "mission_entry_missing".into(),
                });
            }
            continue;
        }
        match crate::rewards::reward_task(shop, reward_index) {
            Ok((task, nodes)) => {
                if nodes.keys().any(|k| plan.resource_tasks.contains_key(k)) {
                    return Err(invalid("activity reward private task conflict"));
                }
                merge_nodes(&mut plan.resource_tasks, &nodes)?;
                reward_index += 1;
                if follow_fight {
                    for phase in plan
                        .shops
                        .iter_mut()
                        .filter(|phase| phase.plan.activity_id == shop.activity_id)
                    {
                        phase.after_fight_reward = Some(task.clone());
                    }
                }
                if !track_receipt {
                    continue;
                }
                let params = task
                    .params
                    .as_object()
                    .unwrap()
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();
                rewards.push(CoreTask {
                    business_id: id.clone(),
                    name: task.name,
                    task_type: task.task_type,
                    params,
                });
                plan.evidence_required
                    .push(EvidenceRequirement::RewardReceipt {
                        business_id: id,
                        activity_id: shop.activity_id.clone(),
                        navigation: task.marker.navigation,
                    });
            }
            Err(error) if track_receipt => plan.failures.push(BusinessFailure {
                id,
                kind: "preparation".into(),
                reason: error.to_string(),
            }),
            Err(_) => {}
        }
    }
    if !rewards.is_empty() {
        let count = rewards.len();
        plan.tasks.splice(position..position, rewards);
        if let Some(clearance) = &mut plan.clearance
            && clearance.before_task.is_some_and(|i| i >= position)
        {
            clearance.before_task = clearance.before_task.map(|i| i + count);
        }
        for phase in &mut plan.processing {
            if phase.before_task >= position {
                phase.before_task += count;
            }
        }
        for phase in &mut plan.shops {
            if phase.after_task >= position {
                phase.after_task += count;
            }
        }
    }
    if plan.tasks.iter().any(|t| t.annihilation_stage().is_some())
        && let Some(context) = input.annihilation_rescue
    {
        context.validate()?;
        merge_nodes(
            &mut plan.resource_tasks,
            &crate::rescue::rescue_nodes(context)?,
        )?;
        plan.annihilation_rescue = Some(context.clone());
    }
    apply_failure_states(&mut plan);
    if plan.tasks.is_empty() {
        return Ok(plan);
    }
    if let Some(params) = &schedule.session.startup {
        plan.businesses.insert(
            0,
            AdmittedBusiness {
                id: "lifecycle:startup".into(),
                kind: BusinessKind::Lifecycle {
                    phase: LifecyclePhase::Startup,
                },
                scope: BusinessScope::Attempt,
                state: PreparedState::Ready,
                dependencies: vec![],
            },
        );
        for business in &mut plan.businesses[1..] {
            if plan
                .tasks
                .iter()
                .any(|task| task.business_id == business.id)
            {
                business.dependencies.push("lifecycle:startup".into());
            }
        }
        plan.tasks.insert(
            0,
            CoreTask {
                business_id: "lifecycle:startup".into(),
                name: "准备游戏会话".into(),
                task_type: "StartUp".into(),
                params: params.clone(),
            },
        );
        for phase in &mut plan.processing {
            phase.before_task += 1;
        }
        if let Some(clearance) = &mut plan.clearance {
            clearance.before_task = clearance.before_task.map(|i| i + 1);
        }
        for phase in &mut plan.shops {
            phase.after_task += 1;
        }
    }
    if let Some(params) = &schedule.session.closedown {
        plan.businesses.push(AdmittedBusiness {
            id: "lifecycle:closedown".into(),
            kind: BusinessKind::Lifecycle {
                phase: LifecyclePhase::CloseDown,
            },
            scope: BusinessScope::Attempt,
            state: PreparedState::Ready,
            dependencies: plan
                .businesses
                .iter()
                .filter(|b| plan.tasks.iter().any(|task| task.business_id == b.id))
                .map(|b| b.id.clone())
                .collect(),
        });
        plan.tasks.push(CoreTask {
            business_id: "lifecycle:closedown".into(),
            name: "结束游戏会话".into(),
            task_type: "CloseDown".into(),
            params: params.clone(),
        });
    }
    plan.businesses.sort_by_key(|business| {
        plan.tasks
            .iter()
            .position(|task| task.business_id == business.id)
            .unwrap_or(usize::MAX)
    });
    Ok(plan)
}

/// Match the bounded structural validation used for frozen private templates.
/// The executor must still decode the image with its normal image library.
pub(super) fn apply_failure_states(plan: &mut DailyPlan) {
    for failure in &plan.failures {
        if let Some(business) = plan.businesses.iter_mut().find(|b| b.id == failure.id) {
            business.state = PreparedState::Failed {
                reason: failure.reason.clone(),
            };
        }
    }
}
