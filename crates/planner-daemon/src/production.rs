//! Production preparation and daemon-side lookups for live executor observations.
use crate::{Result, daily::Definition};
use planner_planning::{
    copilot::{Budget, CopilotSnapshot, MAX_REQUESTS, MAX_RESPONSE, MAX_TOTAL},
    daily::FrozenSources,
};
use planner_runtime::cancellation::Cancellation;
use planner_runtime::http::{Client, Request};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Read,
    time::{Duration, Instant},
};
const COPILOT_API: &str = "https://prts.maa.plus";
pub mod public;
mod stage_scripts;
use std::sync::Arc;
mod copilot_source;
mod environment;
mod executor;
mod prepare;
mod report;
pub use copilot_source::CopilotSource;
pub(crate) use environment::SnapshotHttp;
pub use environment::{Environment, environment_logged};
pub use executor::ManagedExecutor;
pub use prepare::{
    PlanningData, SourceIssue, assemble, bound_navigation, compose, load_data, validate_account,
};
pub use report::business_report;
fn check(cancel: &Cancellation) -> Result<()> {
    if cancel.is_cancelled() {
        Err("preparation cancelled".into())
    } else {
        Ok(())
    }
}
fn preserve_cancellation(
    error: &(dyn std::error::Error + 'static),
    cancel: &Cancellation,
) -> Result<()> {
    check(cancel)?;
    let mut current = Some(error);
    while let Some(error) = current {
        if matches!(
            error.downcast_ref::<planner_runtime::Error>(),
            Some(planner_runtime::Error::Cancelled)
        ) || matches!(
            error.downcast_ref::<planner_assets::Error>(),
            Some(
                planner_assets::Error::Cancelled
                    | planner_assets::Error::Runtime(planner_runtime::Error::Cancelled)
            )
        ) || matches!(
            error.downcast_ref::<crate::account::Error>(),
            Some(crate::account::Error::Cancelled)
        ) {
            return Err(planner_runtime::Error::Cancelled.into());
        }
        current = error.source();
    }
    Ok(())
}
/// Uses only the frozen copy. Changed/missing originals cannot become a new input.
pub fn frozen_sources(definition: &Definition, cancel: &Cancellation) -> Result<FrozenSources> {
    if !definition.frozen {
        return Err("daily definition was not frozen".into());
    }
    let mut sources = FrozenSources::default();
    let mut seen = BTreeSet::new();
    let mut total = 0;
    for file in &definition.files {
        check(cancel)?;
        if !seen.insert(file.original.to_string_lossy().to_lowercase()) {
            return Err("ambiguous frozen file identity".into());
        }
        planner_runtime::cache::reject_reparse(&file.path)?;
        let mut bytes = vec![];
        fs::File::open(&file.path)?
            .take(16 * 1024 * 1024 + 1)
            .read_to_end(&mut bytes)?;
        total += bytes.len();
        if bytes.len() > 16 * 1024 * 1024 || total > 64 * 1024 * 1024 {
            return Err("frozen files exceed preparation budget".into());
        }
        if planner_core::config::revision(&bytes) != file.sha256 {
            return Err("frozen daily attachment changed".into());
        }
        if definition.infrast_plan_only(&file.original) {
            if let Err(error) = sources.insert_json_bytes(file.original.clone(), &bytes) {
                sources
                    .invalid_plans
                    .insert(file.original.clone(), error.to_string());
            }
        } else if file
            .original
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("png"))
        {
            planner_execution::png::decode(&bytes)?;
            sources.images.insert(file.original.clone(), bytes);
        } else {
            sources.insert_json_bytes(file.original.clone(), &bytes)?;
        }
    }
    Ok(sources)
}
/// One bounded public-source unit. No stale-cache fallback or credentials.
/// Ephemeral query input: freezes files locally but never claims an occurrence or intent.
pub fn preview_request(
    config: &planner_core::config::Snapshot,
    profile: &str,
    schedule_id: &str,
    now: i64,
    facts: &crate::daily::PreparationFacts,
    root: &std::path::Path,
) -> Result<crate::daily::DailyRequest> {
    use crate::daily::{DailyRequest, Definition, Occurrence, Phase, Source};
    let schedule = config
        .config
        .schedules
        .iter()
        .find(|s| s.id == schedule_id && s.profiles.iter().any(|p| p == profile))
        .ok_or("preview schedule unavailable")?
        .clone();
    let account = crate::daily::bound_profile(config, profile, schedule.emulator())
        .filter(|p| p.enabled)
        .ok_or("preview profile unavailable")?;
    let mut definition = Definition {
        profile: Some(account),
        inline_id: None,
        schedule,
        files: vec![],
        frozen: false,
    };
    crate::daily::freeze(&mut definition, &root.join("preview-files"))?;
    Ok(DailyRequest {
        occurrence: Occurrence {
            commerce_resume: Default::default(),
            cleared_this_run: Default::default(),
            audit: None,
            repair_resume: None,
            after_audit: None,
            prepared_rosters: Default::default(),
            id: "preview".into(),
            schedule_id: schedule_id.into(),
            profile: profile.into(),
            revision: config.revision.clone(),
            source: Source::Temporary,
            preemptible: false,
            queue_order: None,
            yielded_to_schedule: None,
            override_id: None,
            scheduled_at: now,
            due_at: now,
            expires_at: now.saturating_add(3600),
            state_version: 0,
            phase: Phase::Pending,
            round: crate::daily::DailyRound::Full,
            queue: None,
            definition,
            operation_id: None,
            attempt_id: None,
            retry_number: 0,
            selected_ids: vec![],
            configured_ids: vec![],
            business_manifest: vec![],
            activity_scope: None,
            diagnostics: vec![],
            business: vec![],
            reason: None,
            retry_of: None,
            created_at: Some(now),
            started_at: None,
            finished_at: None,
            attempts: vec![],
        },
        attempt_id: "preview".into(),
        manual_entry: None,
        observation_after: None,
        facts: facts.clone(),
    })
}

/// Only an explicit stopped-instance observation means NotRunning.
pub fn failure_kind(
    error: &(dyn std::error::Error + 'static),
    cancelled: bool,
) -> crate::daily::FailureKind {
    use crate::daily::FailureKind;
    if cancelled {
        return FailureKind::Cancelled;
    }
    match error.downcast_ref::<planner_runtime::Error>() {
        Some(planner_runtime::Error::NotRunning(_)) => FailureKind::NotRunning,
        Some(planner_runtime::Error::Cancelled) => FailureKind::Cancelled,
        _ => FailureKind::Preparation,
    }
}
