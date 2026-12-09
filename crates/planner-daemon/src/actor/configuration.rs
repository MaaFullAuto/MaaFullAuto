//! Reload active configuration and build client snapshots.
use super::Actor;
use crate::protocol::{ApiError, Code, Reply};
use planner_core::config::{self, Snapshot};
use serde_json::{Value, json};

pub(super) fn config_edit_error(error: planner_core::Error) -> ApiError {
    match error {
        planner_core::Error::Invalid(_)
        | planner_core::Error::Toml(_)
        | planner_core::Error::Json(_) => {
            ApiError::new(Code::InvalidConfig, "configuration validation failed")
        }
        other => other.into(),
    }
}

impl Actor {
    pub(super) fn apply_config(&mut self, snapshot: Snapshot) {
        self.observed_revision = Some(snapshot.revision.clone());
        if self
            .snapshot
            .as_ref()
            .is_none_or(|active| active.revision != snapshot.revision)
        {
            let _ = self
                .store
                .event("config", json!({"revision":snapshot.revision,"valid":true}));
        }
        self.snapshot = Some(snapshot);
    }
    pub(super) fn reconcile_config_edit(&mut self) -> std::result::Result<(), ApiError> {
        match self.store.recover_config_edit() {
            Ok(Some(snapshot)) => self.apply_config(snapshot),
            Ok(None) => {}
            Err(error) => {
                if self.snapshot.take().is_some() {
                    let _ = self.store.event("config", json!({"valid":false}));
                }
                return Err(error.into());
            }
        }
        Ok(())
    }
    pub(super) fn reload_config(&mut self) -> std::result::Result<String, ApiError> {
        self.reconcile_config_edit()?;
        let source = config::read_source(&self.options.config);
        self.observed_revision = source
            .as_ref()
            .ok()
            .map(|bytes| config::revision(bytes.as_bytes()));
        let snapshot = source
            .and_then(|source| Snapshot::parse(&source, &self.options.config))
            .map_err(|_| {
                ApiError::new(
                    Code::InvalidConfig,
                    "configuration files could not be loaded and validated",
                )
            })?;
        let revision = snapshot.revision.clone();
        self.apply_config(snapshot);
        Ok(revision)
    }
    pub(super) fn config(&self) -> std::result::Result<&Snapshot, ApiError> {
        self.snapshot.as_ref().ok_or_else(|| {
            ApiError::new(
                Code::InvalidConfig,
                "no active configuration; reload or replace it",
            )
        })
    }
    pub(super) fn snapshot_view(&self, snapshot: &Snapshot) -> Reply {
        crate::config_view::assemble_snapshot(
            snapshot,
            &self.store.orphan_profiles(snapshot)?,
            |profile| {
                if self.emulator_startup.is_some() {
                    None
                } else {
                    crate::account_view::overview(&self.store, profile).ok()
                }
            },
        )
    }
    pub(super) fn config_summary(&self, params: &Value) -> Reply {
        crate::config_view::check_fields(params, &[])?;
        #[cfg(windows)]
        crate::config_view::check_paths(&self.options.config, &self.options.state_dir)?;
        if !self.options.config.exists() {
            return Err(crate::config_view::missing_online_configuration());
        }
        let snapshot = self
            .snapshot
            .as_ref()
            .ok_or_else(crate::config_view::invalid_online_configuration)?;
        self.snapshot_view(snapshot)
    }
    pub(super) fn edit_profile(
        &mut self,
        content: &str,
        revision: &str,
        old: &str,
        new: Option<&str>,
    ) -> std::result::Result<Snapshot, ApiError> {
        if self.maintenance || self.queries > 0 {
            return Err(ApiError::new(Code::Busy, "请等待后台维护或查询完成后重试"));
        }
        match self
            .store
            .edit_profile(&self.options.config, content, revision, old, new)
        {
            Ok(snapshot) => Ok(snapshot),
            Err(error) => {
                self.reconcile_config_edit()?;
                Err(error.into())
            }
        }
    }
}
