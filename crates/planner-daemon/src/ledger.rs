//! Durable projections of independently verified execution evidence. The actor
//! commits these changes together with attempt state; queries only read them.
use crate::{
    Result,
    daily::{NavigationFact, PreparationFacts},
};
use planner_core::{
    config::revision,
    state::{FactChange, Store},
};
use planner_execution::{ExecutionOutcome, LedgerEvent};
use serde_json::{Value, json};
use std::collections::BTreeMap;
fn key(parts: &[&str]) -> String {
    revision(&serde_json::to_vec(parts).expect("string tuple serialization"))
}
fn nonempty(value: &str) -> Result<()> {
    if value.is_empty() || value.len() > 4096 {
        Err("invalid ledger identity".into())
    } else {
        Ok(())
    }
}
fn evidence(values: &[planner_execution::EvidenceRef]) -> Result<()> {
    if values.is_empty()
        || values.len() > 100000
        || values
            .iter()
            .any(|value| value.log.is_empty() || value.line == 0)
    {
        return Err("ledger has no bound actual evidence".into());
    }
    Ok(())
}
pub fn changes(
    store: &Store,
    profile: &str,
    attempt: &str,
    outcome: &ExecutionOutcome,
    now: i64,
) -> Result<Vec<FactChange>> {
    nonempty(profile)?;
    nonempty(attempt)?;
    if outcome.attempt_id != attempt {
        return Err("business outcome belongs to another attempt".into());
    }
    let mut updates: BTreeMap<(&str, String), Value> = BTreeMap::new();
    for (index, event) in outcome.ledger.iter().enumerate() {
        let (namespace, identity, projection) = match event {
            LedgerEvent::CreditFightCompleted {
                observed_at_ms,
                evidence: refs,
            }
            | LedgerEvent::FriendVisitCompleted {
                observed_at_ms,
                evidence: refs,
            } => {
                evidence(refs)?;
                let namespace = if matches!(event, LedgerEvent::FriendVisitCompleted { .. }) {
                    "ledger.friend_visit"
                } else {
                    "ledger.credit_fight"
                };
                let observed = i64::try_from(observed_at_ms / 1000)?;
                let date = chrono::DateTime::from_timestamp(observed, 0)
                    .ok_or("invalid Mall completion timestamp")?;
                let day = planner_core::time::game_day(date).to_string();
                let identity = (namespace, profile.to_owned());
                let persisted = store.fact(namespace, profile)?;
                let previous = updates
                    .get(&identity)
                    .or_else(|| persisted.as_ref().map(|fact| &fact.value));
                if previous.is_some_and(|value| {
                    value["last_completed_game_day"]
                        .as_str()
                        .is_some_and(|previous| previous > day.as_str())
                        || value["completed_at_ms"]
                            .as_u64()
                            .is_some_and(|previous| previous > *observed_at_ms)
                }) {
                    continue;
                }
                (
                    identity.0,
                    identity.1,
                    json!({"profile":profile,"last_completed_game_day":day,"completed_at_ms":observed_at_ms}),
                )
            }

            LedgerEvent::LoginSucceeded {
                business_id,
                observed_at_ms,
                evidence: refs,
                ..
            } => {
                nonempty(business_id)?;
                evidence(refs)?;
                let observed = i64::try_from(observed_at_ms / 1000)?;
                let identity = ("account.login", profile.to_owned());
                let persisted = store.fact(identity.0, profile)?;
                let previous = updates
                    .get(&identity)
                    .or(persisted.as_ref().map(|fact| &fact.value));
                if previous
                    .and_then(|v| v["observedAt"].as_i64())
                    .is_some_and(|at| at > observed)
                {
                    continue;
                }
                (
                    identity.0,
                    identity.1,
                    json!({"profile":profile,"attemptId":attempt,"observedAt":observed,"result":outcome.status}),
                )
            }
            LedgerEvent::ReopenStageCompleted {
                activity_id,
                stage_id,
                is_raid,
                available_from,
                available_until,
                evidence: proof,
            } => {
                nonempty(activity_id)?;
                nonempty(stage_id)?;
                evidence(proof)?;
                if available_from >= available_until
                    || proof.iter().any(|p| {
                        i64::try_from(p.observed_at_ms / 1000).map_or(true, |at| {
                            !(*available_from..*available_until).contains(&at)
                        })
                    })
                {
                    return Err("rerun completion is outside its activity instance".into());
                }
                (
                    "ledger.reopen",
                    key(&[
                        profile,
                        activity_id,
                        &available_from.to_string(),
                        &available_until.to_string(),
                        stage_id,
                        if *is_raid { "raid" } else { "normal" },
                    ]),
                    json!({"profile":profile,"activity_id":activity_id,"stage_id":stage_id,"is_raid":is_raid,"available_from":available_from,"available_until":available_until,"attempt_id":attempt,"completed_at":proof.iter().map(|p| p.observed_at_ms/1000).max()}),
                )
            }
            LedgerEvent::StageCleared {
                activity_id,
                stage_id,
                evidence: proof,
                ..
            }
            | LedgerEvent::StoryViewed {
                activity_id,
                stage_id,
                evidence: proof,
            } => {
                nonempty(activity_id)?;
                nonempty(stage_id)?;
                evidence(proof)?;
                let raid = matches!(event, LedgerEvent::StageCleared { is_raid: true, .. });
                (
                    "ledger.stage",
                    key(&[
                        profile,
                        activity_id,
                        stage_id,
                        if raid { "raid" } else { "normal" },
                    ]),
                    json!({"profile":profile,"activity_id":activity_id,"stage_id":stage_id,"is_raid":raid,"kind":"cleared","source":"execution","attempt_id":attempt,"evidence":proof,"observed_at":now}),
                )
            }
            LedgerEvent::ProxyStageCleared { .. } => continue,
            LedgerEvent::ShopNavigation {
                activity_id,
                fingerprint,
                navigation_revision,
                status,
                evidence: refs,
            } => {
                nonempty(activity_id)?;
                nonempty(fingerprint)?;
                nonempty(navigation_revision)?;
                evidence(refs)?;
                let identity = key(&[profile, activity_id]);
                let previous = updates
                    .get(&("ledger.navigation", identity.clone()))
                    .cloned()
                    .or(store
                        .fact("ledger.navigation", &identity)?
                        .map(|fact| fact.value));
                if previous.is_some_and(|value| {
                    value["fingerprint"] == fingerprint.as_str()
                        && value["navigation_revision"] == navigation_revision.as_str()
                        && value["status"] == "succeeded"
                }) && *status != planner_planning::shop::NavigationStatus::Succeeded
                {
                    continue;
                }
                (
                    "ledger.navigation",
                    identity,
                    json!({"profile":profile,"activity_id":activity_id,"fingerprint":fingerprint,"navigation_revision":navigation_revision,"status":status,"attempt_id":attempt,"evidence":refs}),
                )
            }
            LedgerEvent::ShopCompleted {
                proof,
                evidence: refs,
            } => {
                evidence(refs)?;
                nonempty(&proof.activity_id)?;
                if proof.outcome() != planner_planning::shop::ShopOutcome::Completed {
                    return Err("shop completed ledger has no actual completion proof".into());
                }
                (
                    "ledger.shop",
                    key(&[profile, &proof.activity_id]),
                    json!({"profile":profile,"activity_id":proof.activity_id,"proof":proof,"attempt_id":attempt,"evidence":refs}),
                )
            }
            LedgerEvent::RewardObserved {
                activity_id,
                outcome,
                claim_roi_key,
                claim_roi,
                evidence: refs,
            } => {
                nonempty(activity_id)?;
                nonempty(claim_roi_key)?;
                evidence(refs)?;
                if let Some(rect) = claim_roi {
                    let [x, y, w, h] = *rect;
                    if w == 0
                        || h == 0
                        || x.checked_add(w).is_none_or(|end| end > 1280)
                        || y.checked_add(h).is_none_or(|end| end > 720)
                    {
                        return Err("reward ROI is outside bound game frame".into());
                    }
                    updates.insert(("ledger.roi",key(&[profile,claim_roi_key])),json!({"profile":profile,"activity_id":activity_id,"roi_key":claim_roi_key,"rect":rect,"attempt_id":attempt,"evidence":refs}));
                }
                (
                    "ledger.reward",
                    key(&[profile, activity_id]),
                    json!({"profile":profile,"activity_id":activity_id,"outcome":outcome,"attempt_id":attempt,"evidence":refs}),
                )
            }
            // Weekly progress is fetched from Skland for every preparation.
            // The executor observation remains in the archived outcome only.
            LedgerEvent::WeeklyQuota { .. } => continue,
            LedgerEvent::Processed {
                business_id,
                operator,
                item_id,
                quantity,
                evidence: refs,
            } => {
                nonempty(business_id)?;
                nonempty(operator)?;
                nonempty(item_id)?;
                evidence(refs)?;
                if *quantity == 0 {
                    return Err("processed ledger has no produced quantity".into());
                }
                (
                    "ledger.processed",
                    key(&[profile, attempt, &index.to_string()]),
                    json!({"profile":profile,"business_id":business_id,"operator":operator,"item_id":item_id,"quantity":quantity,"attempt_id":attempt,"evidence":refs}),
                )
            }
            // Intent consumption additionally requires the current applying intent. daily::finished owns that CAS.
            LedgerEvent::ProductionApplied {
                evidence: proof, ..
            } => {
                evidence(proof)?;
                continue;
            }
            LedgerEvent::SssSlotCleared {
                season_id,
                tower_id,
                emergency,
                evidence: refs,
            } => {
                nonempty(season_id)?;
                nonempty(tower_id)?;
                evidence(refs)?;
                let slot = format!(
                    "{tower_id}:{}",
                    if *emergency { "emergency" } else { "normal" }
                );
                let identity = ("ledger.sss_clear", profile.to_owned());
                let persisted = store.fact(identity.0, profile)?;
                let previous = updates
                    .get(&identity)
                    .or_else(|| persisted.as_ref().map(|fact| &fact.value));
                let mut cleared: std::collections::BTreeSet<String> = previous
                    .filter(|v| v["season_id"].as_str() == Some(season_id.as_str()))
                    .and_then(|v| v["cleared"].as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| v.as_str().map(str::to_owned))
                            .collect()
                    })
                    .unwrap_or_default();
                cleared.insert(slot);
                (
                    identity.0,
                    identity.1,
                    json!({
                        "profile": profile,
                        "season_id": season_id,
                        "cleared": cleared.into_iter().collect::<Vec<_>>(),
                        "attempt_id": attempt,
                        "updated_at": now,
                    }),
                )
            }
            LedgerEvent::SssProxyShortage { evidence: refs } => {
                evidence(refs)?;
                let date = chrono::DateTime::from_timestamp(now, 0)
                    .ok_or("invalid SSS proxy shortage timestamp")?;
                let day = planner_core::time::game_day(date).to_string();
                (
                    "ledger.sss_proxy_shortage",
                    profile.to_owned(),
                    json!({
                        "profile": profile,
                        "game_day": day,
                        "attempt_id": attempt,
                        "updated_at": now,
                    }),
                )
            }
        };
        updates.insert((namespace, identity), projection);
    }
    let mut recent = store
        .fact("account.history", profile)?
        .and_then(|f| f.value.as_array().cloned())
        .unwrap_or_default();
    recent.retain(|v| v["attemptId"] != attempt);
    recent.insert(0,json!({"profile":profile,"attemptId":attempt,"finishedAt":now,"result":outcome.status,"businessCount":outcome.businesses.len(),"evidenceCount":outcome.ledger.len(),"callbackLogs":outcome.callback_logs}));
    recent.truncate(200);
    updates.insert(("account.history", profile.into()), json!(recent));
    updates.insert(
        ("ledger.attempt", attempt.into()),
        json!({"profile":profile,"attempt_id":attempt,"sha256":revision(&serde_json::to_vec(outcome)?)}),
    );
    updates
        .into_iter()
        .map(|((namespace, key), value)| {
            Ok(FactChange {
                namespace: namespace.into(),
                expected: store.fact(namespace, &key)?.map(|fact| fact.version),
                key,
                value: Some(value),
            })
        })
        .collect()
}
/// Reads complete projections for one profile without writing a cursor, ROI or intent.
pub fn preparation_facts(store: &Store, profile: &str) -> Result<PreparationFacts> {
    let mut facts = PreparationFacts::default();
    for (_, fact) in store.facts("ledger.stage")? {
        let value = fact.value;
        if value["profile"] != profile
            || (value["is_raid"] != true && value["source"] != "execution")
        {
            continue;
        }
        let activity = value["activity_id"]
            .as_str()
            .ok_or("stage activity projection missing")?;
        let stage = value["stage_id"]
            .as_str()
            .ok_or("stage projection missing")?;
        let raid = value["is_raid"]
            .as_bool()
            .ok_or("stage difficulty projection missing")?;
        facts
            .completed
            .entry(activity.into())
            .or_default()
            .insert((stage.into(), raid));
    }
    for (_, fact) in store.facts("ledger.reopen")? {
        if fact.value["profile"] == profile {
            facts.reopen_runs.push(serde_json::from_value(fact.value)?);
        }
    }
    for (_, fact) in store.facts("ledger.shop")? {
        let value = fact.value;
        if value["profile"] == profile {
            let proof: planner_planning::shop::ShopProof =
                serde_json::from_value(value["proof"].clone())?;
            facts.shop_proofs.insert(proof.activity_id.clone(), proof);
        }
    }
    for (_, fact) in store.facts("ledger.navigation")? {
        let value = fact.value;
        if value["profile"] == profile {
            let activity = value["activity_id"]
                .as_str()
                .ok_or("navigation activity missing")?;
            facts.navigation_status.insert(
                activity.into(),
                serde_json::from_value(value["status"].clone())?,
            );
            facts.navigation_bindings.insert(
                activity.into(),
                NavigationFact {
                    fingerprint: value["fingerprint"]
                        .as_str()
                        .ok_or("navigation fingerprint missing")?
                        .into(),
                    navigation_revision: value["navigation_revision"]
                        .as_str()
                        .ok_or("navigation revision missing")?
                        .into(),
                    status: serde_json::from_value(value["status"].clone())?,
                },
            );
        }
    }
    for (_, fact) in store.facts("ledger.roi")? {
        let value = fact.value;
        if value["profile"] == profile {
            let roi_key = value["roi_key"]
                .as_str()
                .ok_or("ROI projection key missing")?;
            facts.claim_rois.insert(
                roi_key.into(),
                serde_json::from_value(value["rect"].clone())?,
            );
        }
    }
    for (_, fact) in store.facts("ledger.credit_fight")? {
        if fact.value["profile"] == profile
            && let Some(day) = fact.value["last_completed_game_day"]
                .as_str()
                .or_else(|| fact.value["game_day"].as_str())
        {
            facts.credit_fight_days.insert(day.into());
        }
    }
    if let Some(fact) = store.fact("ledger.friend_visit", profile)? {
        facts.last_friend_visit_day = Some(
            fact.value["last_completed_game_day"]
                .as_str()
                .ok_or("missing friend visit game day")?
                .to_owned(),
        );
    }
    if let Some(fact) = store.fact("ledger.sss_clear", profile)?
        && let Some(season_id) = fact.value["season_id"].as_str()
    {
        let mut set = std::collections::BTreeSet::new();
        if let Some(arr) = fact.value["cleared"].as_array() {
            for item in arr.iter().filter_map(Value::as_str) {
                if let Some((tower, mode)) = item.rsplit_once(':') {
                    set.insert((tower.to_owned(), mode == "emergency"));
                }
            }
        }
        facts.sss_cleared.insert(season_id.to_owned(), set);
    }
    if let Some(fact) = store.fact("ledger.sss_proxy_shortage", profile)?
        && let Some(day) = fact.value["game_day"].as_str()
    {
        facts.sss_proxy_shortage_day = Some(day.to_owned());
    }
    Ok(facts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use planner_execution::{EvidenceRef, ExecutionStatus};

    #[test]
    fn verified_clearance_survives_reopen_and_legacy_unverified_facts_are_ignored() {
        let root = tempfile::tempdir().unwrap();
        let mut store = Store::open(root.path()).unwrap();
        let now = 2000;
        let profile = "fixture";
        store.put_fact("ledger.stage", "legacy", None, json!({
            "profile":profile,"activity_id":"event","stage_id":"legacy","is_raid":false,"source":"manual"
        })).unwrap();
        let evidence = vec![EvidenceRef {
            log: "callbacks.jsonl".into(),
            line: 1,
            observed_at_ms: 2_000_000,
        }];
        let outcome = ExecutionOutcome {
            attempt_id: "clearance".into(),
            status: ExecutionStatus::Finished,
            businesses: vec![],
            callback_logs: vec![],
            interrupted_businesses: vec![],
            reason: None,
            ledger: vec![
                LedgerEvent::StageCleared {
                    activity_id: "event".into(),
                    stage_id: "normal".into(),
                    is_raid: false,
                    script_id: 1,
                    evidence: evidence.clone(),
                },
                LedgerEvent::StageCleared {
                    activity_id: "event".into(),
                    stage_id: "raid".into(),
                    is_raid: true,
                    script_id: 2,
                    evidence: evidence.clone(),
                },
                LedgerEvent::ReopenStageCompleted {
                    activity_id: "rerun".into(),
                    stage_id: "proxy".into(),
                    is_raid: false,
                    available_from: 1000,
                    available_until: 3000,
                    evidence,
                },
            ],
        };
        let changes = changes(&store, profile, &outcome.attempt_id, &outcome, now).unwrap();
        store.commit_control(&changes, &[], &[]).unwrap();

        let check = |store: &Store| {
            let facts = preparation_facts(store, profile).unwrap();
            assert_eq!(
                facts.completed["event"],
                [("normal".into(), false), ("raid".into(), true)].into()
            );
            assert_eq!(facts.reopen_runs.len(), 1);
            assert_eq!(facts.reopen_runs[0].stage_id, "proxy");
            assert_eq!(facts.reopen_runs[0].available_from, 1000);
            assert_eq!(facts.reopen_runs[0].available_until, 3000);
            assert!(
                preparation_facts(store, "other")
                    .unwrap()
                    .completed
                    .is_empty()
            );
        };
        check(&store);
        drop(store);

        let store = Store::open(root.path()).unwrap();
        check(&store);
        assert!(store.fact("ledger.stage", "legacy").unwrap().is_none());
    }

    #[test]
    fn sss_season_ledger_accumulates_and_resets_on_new_season() {
        let root = tempfile::tempdir().unwrap();
        let mut store = Store::open(root.path()).unwrap();
        let ev = vec![planner_execution::EvidenceRef {
            log: "cb.jsonl".into(),
            line: 1,
            observed_at_ms: 1,
        }];
        let make = |attempt: &str, season: &str, tower: &str, emergency: bool| ExecutionOutcome {
            attempt_id: attempt.into(),
            status: planner_execution::ExecutionStatus::Finished,
            businesses: vec![],
            callback_logs: vec![],
            interrupted_businesses: vec![],
            reason: None,
            ledger: vec![LedgerEvent::SssSlotCleared {
                season_id: season.into(),
                tower_id: tower.into(),
                emergency,
                evidence: ev.clone(),
            }],
        };

        let o1 = make("a1", "tower_season_12", "tower_n_10", false);
        let c1 = changes(&store, "alpha", "a1", &o1, 100).unwrap();
        store.commit_control(&c1, &[], &[]).unwrap();

        let o2 = make("a2", "tower_season_12", "tower_n_10", true);
        let c2 = changes(&store, "alpha", "a2", &o2, 200).unwrap();
        store.commit_control(&c2, &[], &[]).unwrap();

        let f12 = preparation_facts(&store, "alpha").unwrap();
        assert_eq!(
            f12.sss_cleared["tower_season_12"],
            [("tower_n_10".into(), false), ("tower_n_10".into(), true)].into()
        );

        // Big-cycle rotation to tower_season_13 automatically clears tower_season_12 records.
        let o3 = make("a3", "tower_season_13", "tower_n_22", false);
        let c3 = changes(&store, "alpha", "a3", &o3, 300).unwrap();
        store.commit_control(&c3, &[], &[]).unwrap();

        let f13 = preparation_facts(&store, "alpha").unwrap();
        assert!(!f13.sss_cleared.contains_key("tower_season_12"));
        assert_eq!(
            f13.sss_cleared["tower_season_13"],
            [("tower_n_22".into(), false)].into()
        );
    }

    #[test]
    fn sss_proxy_shortage_persists_game_day_for_same_day_cooldown() {
        let root = tempfile::tempdir().unwrap();
        let mut store = Store::open(root.path()).unwrap();
        let ev = vec![planner_execution::EvidenceRef {
            log: "cb.jsonl".into(),
            line: 5,
            observed_at_ms: 5,
        }];
        let outcome = ExecutionOutcome {
            attempt_id: "shortage-1".into(),
            status: planner_execution::ExecutionStatus::Finished,
            businesses: vec![],
            callback_logs: vec![],
            interrupted_businesses: vec![],
            reason: None,
            ledger: vec![LedgerEvent::SssProxyShortage { evidence: ev }],
        };
        // 2026-12-09 02:30 UTC+8 (2026-12-08 18:30 UTC) belongs to game day 2026-12-08.
        let before_reset = chrono::DateTime::parse_from_rfc3339("2026-12-09T02:30:00+08:00")
            .unwrap()
            .timestamp();
        let c = changes(&store, "alpha", "shortage-1", &outcome, before_reset).unwrap();
        store.commit_control(&c, &[], &[]).unwrap();

        let facts = preparation_facts(&store, "alpha").unwrap();
        assert_eq!(facts.sss_proxy_shortage_day.as_deref(), Some("2026-12-08"));
        assert!(
            preparation_facts(&store, "other")
                .unwrap()
                .sss_proxy_shortage_day
                .is_none()
        );
    }
}
