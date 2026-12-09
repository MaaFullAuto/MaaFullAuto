use crate::{
    Result,
    activity::{ActivityData, SideStory, is_ss_reopen},
    catalog::{GameCatalog, StageKey, activity_scope, matches_story, ss_reopen_scope},
    clearance::{self, MissingCopilot, PreparedClearance, SelectionDecision},
    copilot::{self, Budget, Collection, CopilotSnapshot, FormationReuse, Script},
    invalid, object, text,
};
use std::collections::{BTreeMap, BTreeSet};
pub fn current_activity<'a>(
    catalog: &GameCatalog,
    activity: &'a ActivityData,
    now: i64,
    completed: Option<&BTreeMap<String, BTreeSet<StageKey>>>,
) -> Result<(&'a SideStory, String)> {
    let mut stories: Vec<_> = activity.active_side_stories(now).collect();
    stories.sort_by_key(|s| s.window.ends_at);
    let mut first = None;
    for story in stories {
        let matches: Vec<_> = object(&catalog.activity_table["basicInfo"])?
            .values()
            .filter(|v| {
                matches_story(v, story)
                    && v["startTime"].as_i64().is_some_and(|t| t <= now)
                    && v["endTime"].as_i64().is_some_and(|t| now <= t)
            })
            .collect();
        if matches.len() != 1 {
            return Err(invalid("current activity is not uniquely associated"));
        }
        let id = text(matches[0], "id")?;
        first.get_or_insert((story, id.clone()));
        let Some(completed) = completed else {
            return Ok((story, id));
        };
        let scope = if is_ss_reopen(&story.key) {
            ss_reopen_scope(catalog, &id, Some(now))?
        } else {
            activity_scope(catalog, &id, Some(now))?
        };
        let known = completed.get(&id);
        if !scope.catalog_complete
            || !scope
                .required
                .iter()
                .all(|k| known.is_some_and(|c| c.contains(k)))
        {
            return Ok((story, id));
        }
    }
    first.ok_or_else(|| invalid("no currently open activity"))
}
/// Check the currently open objectives before requiring an operator roster or a job source.
pub fn clearance_needed(
    catalog: &GameCatalog,
    activity: &ActivityData,
    completed: &BTreeMap<String, BTreeSet<StageKey>>,
    now: i64,
) -> Result<bool> {
    let (story, id) = current_activity(catalog, activity, now, Some(completed))?;
    let scope = if is_ss_reopen(&story.key) {
        ss_reopen_scope(catalog, &id, Some(now))?
    } else {
        activity_scope(catalog, &id, Some(now))?
    };
    Ok(!scope.catalog_complete
        || scope.required.iter().any(|stage| {
            completed
                .get(&id)
                .is_none_or(|known| !known.contains(stage))
        }))
}

/// Return the prefix and normal/EX/S/TR region from a conventional activity code.
pub(crate) fn region_code(code: &str) -> Option<(String, String)> {
    let parts: Vec<_> = code.split('-').collect();
    let (prefix, region, n) = match parts.as_slice() {
        [prefix, n] => (*prefix, "normal", *n),
        [prefix, region, n] if matches!(*region, "EX" | "S" | "TR") => (
            *prefix,
            if *region == "TR" { "normal" } else { *region },
            *n,
        ),
        _ => return None,
    };
    if prefix.is_empty()
        || !prefix.bytes().all(|b| b.is_ascii_alphanumeric())
        || n.is_empty()
        || !n.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    Some((prefix.into(), region.into()))
}
fn title_matches(title: &str, prefix: &str, story: &str) -> bool {
    if title.contains(story) {
        return true;
    }
    let title = title.to_ascii_lowercase();
    let prefix = prefix.to_ascii_lowercase();
    for (index, _) in title.match_indices(&prefix) {
        let before = title[..index].chars().next_back();
        let after = title[index + prefix.len()..].chars().next();
        if before.is_none_or(|c| !c.is_ascii_alphanumeric())
            && after.is_none_or(|c| !c.is_ascii_alphanumeric())
        {
            return true;
        }
    }
    false
}
type CandidateSelection = (
    Vec<Script>,
    BTreeMap<u64, Vec<String>>,
    Vec<String>,
    bool,
    Option<String>,
);
/// The selector requests the index and candidate contents only when a pending region needs them.
pub trait CollectionSource {
    type Error: From<crate::Error>;
    fn collections(&mut self) -> std::result::Result<Vec<Collection>, Self::Error>;
    fn ensure_set(&mut self, id: u64) -> std::result::Result<&CopilotSnapshot, Self::Error>;
    fn standalone(
        &mut self,
        stage: &StageKey,
        owned: &dyn copilot::OperatorEligibility,
    ) -> std::result::Result<Option<Script>, Self::Error>;
}
impl CollectionSource for &CopilotSnapshot {
    type Error = crate::Error;
    fn collections(&mut self) -> Result<Vec<Collection>> {
        CopilotSnapshot::collections(self, &mut Budget::default())
    }
    fn ensure_set(&mut self, _: u64) -> Result<&CopilotSnapshot> {
        Ok(self)
    }
    fn standalone(
        &mut self,
        stage: &StageKey,
        _: &dyn copilot::OperatorEligibility,
    ) -> Result<Option<Script>> {
        Ok(self.standalone.get(stage).cloned())
    }
}
#[allow(clippy::too_many_arguments)]
pub fn select_sets(
    mut source: &CopilotSnapshot,
    activity: &ActivityData,
    catalog: &GameCatalog,
    owned: &dyn copilot::OperatorEligibility,
    completed: &BTreeSet<StageKey>,
    collections: &[Collection],
    now: i64,
    activity_id: Option<&str>,
) -> Result<PreparedClearance> {
    select_sets_from(
        &mut source,
        activity,
        catalog,
        owned,
        completed,
        Some(collections),
        now,
        activity_id,
    )
}
#[allow(clippy::too_many_arguments)]
fn select_sets_from<S: CollectionSource>(
    source: &mut S,
    activity: &ActivityData,
    catalog: &GameCatalog,
    owned: &dyn copilot::OperatorEligibility,
    completed: &BTreeSet<StageKey>,
    collections: Option<&[Collection]>,
    now: i64,
    activity_id: Option<&str>,
) -> std::result::Result<PreparedClearance, S::Error> {
    let (story, id) = if let Some(id) = activity_id {
        let name = text(&catalog.activity_table["basicInfo"][id], "name")?;
        let stories: Vec<_> = activity
            .active_side_stories(now)
            .filter(|s| s.name == name)
            .collect();
        if stories.len() != 1 {
            return Err(invalid("selected activity is not uniquely active").into());
        }
        (stories[0], id.into())
    } else {
        current_activity(catalog, activity, now, None)?
    };
    let mut base = clearance::prepare_clearance(&[], catalog, activity, now, Some(&id))?;
    let stages = catalog.stages();
    let mut regions: BTreeMap<String, BTreeSet<StageKey>> = BTreeMap::new();
    let mut prefix = None;
    for (identifier, raid) in &base.plan.required {
        let stage = &stages[identifier];
        let code = stage["code"].as_str().unwrap_or("");
        let Some((p, region)) = region_code(code) else {
            continue;
        };
        if stage["isStoryOnly"] == true || stage["levelId"].as_str().is_none_or(|v| v.is_empty()) {
            continue;
        }
        if prefix.as_ref().is_some_and(|v| v != &p) {
            return Err(invalid("activity stage prefixes differ").into());
        }
        prefix = Some(p);
        let zone = text(stage, "zoneId")?;
        let valid = &catalog.zone_table["zoneValidInfo"][&zone];
        if !valid["startTs"].as_i64().is_some_and(|s| s <= now)
            || !valid["endTs"].as_i64().is_some_and(|e| now <= e)
            || catalog.stage_table["stageValidInfo"][identifier]["startTs"]
                .as_i64()
                .unwrap_or(0)
                > now
        {
            continue;
        }
        if !completed.contains(&(identifier.clone(), *raid)) {
            regions
                .entry(region)
                .or_default()
                .insert((identifier.clone(), *raid));
        }
    }
    base.plan.completed = completed.clone();
    if regions.is_empty() {
        clearance::add_tutorial_barriers(&mut base, catalog, now)?;
        return Ok(base);
    }
    let loaded;
    let collections = match collections {
        Some(rows) => rows,
        None => {
            loaded = source.collections()?;
            &loaded
        }
    };
    let candidates =
        matching_collections(collections, prefix.as_deref().unwrap_or(""), &story.name)?;
    let mut budget = Budget::default();
    let mut downloaded = BTreeMap::<u64, Vec<Script>>::new();
    let mut selected: Vec<Script> = vec![];
    let mut formation_groups = BTreeMap::new();
    let mut decisions = vec![];
    let mut fallback = BTreeMap::new();
    let mut partial = BTreeMap::new();
    for region in ["normal", "EX", "S"] {
        let Some(needed) = regions.get(region).filter(|v| !v.is_empty()) else {
            continue;
        };
        let mut rejected = vec![];
        let mut decision = None;
        for row in &candidates {
            let snapshot = source.ensure_set(row.id)?;
            let result: Result<CandidateSelection> = (|| {
                if let std::collections::btree_map::Entry::Vacant(entry) = downloaded.entry(row.id)
                {
                    entry.insert(snapshot.set(row.id, &mut budget)?);
                }
                let scripts = &downloaded[&row.id];
                clearance::prepare_clearance(scripts, catalog, activity, now, None)?;
                let codes: BTreeSet<_> = needed
                    .iter()
                    .map(|(id, _)| text(&stages[id], "code"))
                    .collect::<Result<_>>()?;
                let mut usable = vec![];
                let mut borrowed = BTreeMap::new();
                for script in scripts {
                    let stage = text(&script.document, "stage_name")?;
                    let code = text(
                        stages
                            .get(&stage)
                            .ok_or_else(|| invalid("unknown source script stage"))?,
                        "code",
                    )?;
                    if !codes.contains(&code) {
                        continue;
                    }
                    if let Ok(fixed) = copilot::resolve_formation(&script.document, owned, 0) {
                        borrowed.insert(script.id, fixed.missing);
                        usable.push(Script {
                            id: script.id,
                            document: fixed.document,
                        });
                    }
                }
                let covered: BTreeMap<_, _> = if usable.is_empty() {
                    BTreeMap::new()
                } else {
                    clearance::prepare_clearance(&usable, catalog, activity, now, None)?
                        .plan
                        .targets
                        .into_iter()
                        .map(|t| ((t.target.stage_id, t.target.is_raid), t.target.script_id))
                        .collect()
                };
                let battle_needed: BTreeSet<_> = needed
                    .iter()
                    .filter(|(id, _)| !clearance::is_tutorial(&stages[id]))
                    .cloned()
                    .collect();
                if usable.is_empty() || battle_needed.iter().any(|key| !covered.contains_key(key)) {
                    let by_id: BTreeMap<_, _> =
                        usable.iter().map(|script| (script.id, script)).collect();
                    for (key, id) in covered {
                        if region == "normal" && needed.contains(&key) {
                            partial.entry(key).or_insert_with(|| by_id[&id].clone());
                        }
                    }
                    return Err(invalid(
                        "collection does not cover every pending battle with usable formation",
                    ));
                }
                let missing_tutorials = needed
                    .iter()
                    .filter(|key| !covered.contains_key(*key))
                    .filter(|(id, raid)| !*raid && clearance::is_tutorial(&stages[id]))
                    .map(|(id, _)| id.clone())
                    .collect();
                let (reuse, reason) = if row.name.contains("一摆到底") {
                    match copilot::shared_formation(scripts, owned)? {
                        FormationReuse::Ready(fixed) => {
                            for script in &mut usable {
                                script.document = fixed[&script.id].clone();
                            }
                            (true, None)
                        }
                        FormationReuse::Unavailable(reason) => (false, Some(reason.into())),
                    }
                } else {
                    (false, Some("not_one_placement".into()))
                };
                Ok((usable, borrowed, missing_tutorials, reuse, reason))
            })();
            match result {
                Ok((usable, borrowed, missing_tutorials, reuse, reason)) => {
                    if region == "normal" {
                        for id in &missing_tutorials {
                            fallback.insert((id.clone(), false), region);
                        }
                    }
                    for script in usable {
                        if reuse {
                            formation_groups.insert(script.id, format!("set-{}", row.id));
                        }
                        if let Some(old) = selected.iter_mut().find(|s| s.id == script.id) {
                            *old = script;
                        } else {
                            selected.push(script);
                        }
                    }
                    decision = Some(SelectionDecision {
                        region: region.into(),
                        status: "selected".into(),
                        set_id: Some(row.id),
                        name: Some(row.name.clone()),
                        missing_operators: borrowed,
                        missing_tutorials,
                        formation_reuse: reuse,
                        formation_reuse_reason: reason,
                        rejected: rejected.clone(),
                    });
                    break;
                }
                Err(error) => {
                    if budget.total >= copilot::MAX_TOTAL
                        || budget.requests >= copilot::MAX_REQUESTS
                    {
                        return Err(
                            invalid("automatic copilot search exceeded download budget").into()
                        );
                    }
                    rejected.push((row.id, error.to_string()));
                }
            }
        }
        if decision.is_none() && region == "normal" {
            for key in needed {
                fallback.insert(key.clone(), region);
            }
        }
        decisions.push(decision.unwrap_or(SelectionDecision {
            region: region.into(),
            status: "no_usable_set".into(),
            set_id: None,
            name: None,
            missing_operators: BTreeMap::new(),
            missing_tutorials: vec![],
            formation_reuse: false,
            formation_reuse_reason: None,
            rejected,
        }));
    }
    let mut covered = BTreeSet::new();
    for key in fallback.keys() {
        if covered.contains(key) {
            continue;
        }
        let script = match partial.remove(key) {
            Some(script) => Some(script),
            None => source.standalone(key, owned)?,
        };
        let Some(script) = script else {
            continue;
        };
        if selected.iter().any(|s| s.id == script.id) {
            continue;
        }
        let script_coverage =
            covered_stages(std::slice::from_ref(&script), catalog, activity, now)?;
        if !script_coverage.contains(key) {
            continue;
        }
        covered.extend(script_coverage);
        selected.push(script);
    }
    if !selected.is_empty() {
        base = clearance::prepare_clearance(&selected, catalog, activity, now, Some(&id))?;
        base.plan.completed = completed.clone();
        for target in &mut base.plan.targets {
            if let Some(group) = formation_groups.get(&target.target.script_id) {
                target.formation_group = Some(group.clone());
            }
        }
    }
    let covered: BTreeSet<_> = base
        .plan
        .targets
        .iter()
        .map(|t| (t.target.stage_id.clone(), t.target.is_raid))
        .collect();
    base.plan.missing_copilots = regions
        .iter()
        .flat_map(|(region, needed)| needed.difference(&covered).map(move |key| (region, key)))
        .map(|(region, key)| MissingCopilot {
            stage: key.clone(),
            code: stages[&key.0]["code"].as_str().unwrap_or_default().into(),
            region: region.clone(),
        })
        .collect();
    clearance::add_raid_probes(&mut base, catalog)?;
    clearance::add_tutorial_barriers(&mut base, catalog, now)?;
    if !fallback.is_empty() || !base.plan.missing_copilots.is_empty() {
        clearance::keep_reachable(&mut base.plan, catalog)?;
        let mut regions = BTreeSet::new();
        let mut files = BTreeSet::new();
        for target in &base.plan.targets {
            if let Some(file) = target
                .filename
                .as_deref()
                .and_then(|f| f.strip_prefix("@file:"))
            {
                files.insert(file);
            }
            if matches!(target.kind, clearance::TargetKind::Battle)
                && let Some(region) =
                    fallback.get(&(target.target.stage_id.clone(), target.target.is_raid))
            {
                regions.insert(*region);
            }
        }
        base.attachments
            .retain(|file, _| files.contains(file.as_str()));
        for decision in &mut decisions {
            if decision.set_id.is_none() && regions.contains(decision.region.as_str()) {
                decision.status = "individual_scripts".into();
            }
        }
    }
    base.plan.selection = decisions;
    Ok(base)
}

fn covered_stages(
    scripts: &[Script],
    catalog: &GameCatalog,
    activity: &ActivityData,
    now: i64,
) -> Result<BTreeSet<StageKey>> {
    if scripts.is_empty() {
        return Ok(BTreeSet::new());
    }
    Ok(
        clearance::prepare_clearance(scripts, catalog, activity, now, None)?
            .plan
            .targets
            .into_iter()
            .map(|t| (t.target.stage_id, t.target.is_raid))
            .collect(),
    )
}
pub fn prepare_automatic(
    mut source: &CopilotSnapshot,
    catalog: &GameCatalog,
    activity: &ActivityData,
    owned: &dyn copilot::OperatorEligibility,
    completed_by_activity: &BTreeMap<String, BTreeSet<StageKey>>,
    now: i64,
) -> Result<PreparedClearance> {
    prepare_automatic_from(
        &mut source,
        catalog,
        activity,
        owned,
        completed_by_activity,
        now,
    )
}
pub fn prepare_automatic_from<S: CollectionSource>(
    source: &mut S,
    catalog: &GameCatalog,
    activity: &ActivityData,
    owned: &dyn copilot::OperatorEligibility,
    completed_by_activity: &BTreeMap<String, BTreeSet<StageKey>>,
    now: i64,
) -> std::result::Result<PreparedClearance, S::Error> {
    let (story, id) = current_activity(catalog, activity, now, Some(completed_by_activity))?;
    let empty = BTreeSet::new();
    let completed = completed_by_activity.get(&id).unwrap_or(&empty);
    if is_ss_reopen(&story.key) {
        return Ok(clearance::prepare_reopen(
            catalog,
            story,
            &id,
            completed,
            &owned.names(),
            now,
        )?);
    }
    select_sets_from(
        source,
        activity,
        catalog,
        owned,
        completed,
        None,
        now,
        Some(&id),
    )
}

fn matching_collections<'a>(
    collections: &'a [Collection],
    prefix: &str,
    story: &str,
) -> Result<Vec<&'a Collection>> {
    let mut candidates: Vec<_> = collections
        .iter()
        .filter(|r| title_matches(&r.name, prefix, story))
        .collect();
    if candidates
        .iter()
        .any(|c| c.creator_id != copilot::CREATOR_ID)
    {
        return Err(invalid("unapproved collection creator"));
    }
    candidates.sort_by(|a, b| {
        (!a.name.contains("一摆到底"))
            .cmp(&(!b.name.contains("一摆到底")))
            .then_with(|| b.id.cmp(&a.id))
    });
    Ok(candidates)
}
/// Public preparation may fetch this stable superset; final selection remains select_sets.
pub fn candidate_collection_ids(
    source: &CopilotSnapshot,
    catalog: &GameCatalog,
    activity: &ActivityData,
    now: i64,
    completed: &BTreeMap<String, BTreeSet<StageKey>>,
) -> Result<Vec<u64>> {
    let (story, id) = current_activity(catalog, activity, now, Some(completed))?;
    let base = clearance::prepare_clearance(&[], catalog, activity, now, Some(&id))?;
    if base.plan.required.iter().all(|stage| {
        completed
            .get(&id)
            .is_some_and(|known| known.contains(stage))
    }) {
        return Ok(vec![]);
    }
    let mut prefix = None;
    for (id, _) in &base.plan.required {
        let stage = &catalog.stages()[id];
        if stage["levelId"].as_str().is_none_or(|v| v.is_empty()) {
            continue;
        }
        if let Some((value, _)) = region_code(stage["code"].as_str().unwrap_or("")) {
            if prefix.as_ref().is_some_and(|previous| previous != &value) {
                return Err(invalid("activity stage prefixes differ"));
            }
            prefix = Some(value);
        }
    }
    let Some(prefix) = prefix else {
        return Ok(vec![]);
    };
    let collections = source.collections(&mut Budget::default())?;
    Ok(matching_collections(&collections, &prefix, &story.name)?
        .into_iter()
        .map(|row| row.id)
        .collect())
}
