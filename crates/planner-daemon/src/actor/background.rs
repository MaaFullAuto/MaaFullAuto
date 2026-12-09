//! Schedule timed work and calculate the next wakeup.
use super::Actor;
use super::job::{WORKER_EXIT_GRACE, worker_log};
use crate::daily;
use std::time::{Duration, Instant};

impl Actor {
    pub(super) fn schedule_background(&mut self, evaluated_at: i64) {
        let _ = daily::compact(&mut self.store);
        if self.drain_if_store_failed() {
            return;
        }
        self.activity_gc_at = if self.jobs.is_empty() {
            let cache = self
                .snapshot
                .as_ref()
                .map(|snapshot| snapshot.config.maa_core.directory.join("cache"));
            match crate::activity_state::collect_with_assets(
                &mut self.store,
                evaluated_at,
                cache.as_deref(),
            ) {
                Ok((_, next)) => next,
                Err(error) => {
                    let _ = self.store.append_log(&crate::logging::record(
                        "daemon",
                        "error",
                        "activity_cleanup",
                        &format!("活动状态清理失败：{error}"),
                    ));
                    Some(evaluated_at.saturating_add(60))
                }
            }
        } else {
            None
        };
        if self.drain_if_store_failed() {
            return;
        }
        let _ = self.automatic_maintenance(evaluated_at);
        if self.drain_if_store_failed() {
            return;
        }
        if let Err(error) = self.schedule_audits(evaluated_at) {
            worker_log(
                &self.store,
                "",
                "error",
                &format!("基建复核调度失败：{error}"),
            );
        }
        if !self.drain_if_store_failed() {
            self.schedule_daily(evaluated_at);
        }
        if !self.drain_if_store_failed() {
            self.schedule_skland_checkins(evaluated_at);
        }
        if !self.drain_if_store_failed() {
            self.schedule_arkgacha_uploads(evaluated_at);
        }
        if !self.drain_if_store_failed() {
            let _ = self.sync_alerts();
        }
    }

    pub(super) fn spawn_skland_checkin(&mut self, profile_name: &str, now: i64) -> bool {
        if self.draining || self.checkin_inflight.contains(profile_name) {
            return false;
        }
        let Some(snapshot) = self.snapshot.as_ref() else {
            return false;
        };
        let Some(profile) = snapshot
            .config
            .profiles
            .iter()
            .find(|p| p.name == profile_name)
        else {
            return false;
        };
        let auth_dir = snapshot.config.skland.auth_dir.clone();
        if !crate::skland_checkin::auth_path_for(&auth_dir, &profile.name).is_file() {
            return false;
        }
        let name = profile.name.clone();
        let character = profile.character_name.clone();
        let day = crate::skland_checkin::shanghai_day(now);
        self.checkin_inflight.insert(name.clone());
        let sender = self.sender.clone();
        std::thread::spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                crate::skland_checkin::run_profile_checkin(
                    &auth_dir,
                    &name,
                    character.as_deref(),
                    now,
                )
            }))
            .unwrap_or_else(|_| Err("森空岛签到线程异常中止".into()));
            let _ = sender.send(super::Message::SklandCheckinDone(name, day, now, result));
        });
        true
    }

    fn schedule_skland_checkins(&mut self, now: i64) {
        if self.draining {
            return;
        }
        let Some(snapshot) = self.snapshot.clone() else {
            return;
        };
        let due = crate::skland_checkin::due_profiles(
            &self.store,
            &snapshot,
            now,
            &self.checkin_inflight,
        );
        for profile in due {
            self.spawn_skland_checkin(&profile, now);
        }
    }

    pub(super) fn spawn_arkgacha_upload(&mut self, profile_name: &str, now: i64) -> bool {
        if self.draining || self.arkgacha_inflight.contains(profile_name) {
            return false;
        }
        let Some(snapshot) = self.snapshot.as_ref() else {
            return false;
        };
        let Some(profile) = snapshot
            .config
            .profiles
            .iter()
            .find(|p| p.name == profile_name)
        else {
            return false;
        };
        let auth_dir = snapshot.config.skland.auth_dir.clone();
        if !crate::skland_checkin::auth_path_for(&auth_dir, &profile.name).is_file() {
            return false;
        }
        let name = profile.name.clone();
        let day = crate::skland_checkin::shanghai_day(now);
        self.arkgacha_inflight.insert(name.clone());
        let sender = self.sender.clone();
        std::thread::spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                crate::arkgacha::run_profile_upload(&auth_dir, &name)
            }))
            .unwrap_or_else(|_| Err("ArkGacha 上传线程异常中止".into()));
            let _ = sender.send(super::Message::ArkGachaDone(name, day, now, result));
        });
        true
    }

    fn schedule_arkgacha_uploads(&mut self, now: i64) {
        if self.draining {
            return;
        }
        let Some(snapshot) = self.snapshot.clone() else {
            return;
        };
        let due =
            crate::arkgacha::due_profiles(&self.store, &snapshot, now, &self.arkgacha_inflight);
        for profile in due {
            self.spawn_arkgacha_upload(&profile, now);
        }
    }
    pub(super) fn next_wake(&self, evaluated_at: i64) -> Option<Duration> {
        if self.store_failed {
            return self
                .jobs
                .values()
                .any(|job| job.worker.is_some())
                .then_some(Duration::from_secs(1));
        }
        let now = Instant::now();
        let mut deadlines = Vec::new();
        let wall_now = self.runtime.now();
        let wall_deadlines = self.wall_deadline(evaluated_at).and_then(|maintenance| {
            Ok(maintenance
                .into_iter()
                .chain(daily::next_wake(
                    &self.store,
                    self.snapshot.as_ref(),
                    evaluated_at,
                )?)
                .chain(crate::skland_checkin::next_wake(
                    &self.store,
                    self.snapshot.as_ref(),
                    evaluated_at,
                ))
                .chain(crate::arkgacha::next_wake(
                    &self.store,
                    self.snapshot.as_ref(),
                    evaluated_at,
                ))
                .chain(self.activity_gc_at)
                .min())
        });
        match wall_deadlines {
            Ok(Some(at)) => deadlines.push(Duration::from_secs(
                at.saturating_sub(wall_now).max(0) as u64
            )),
            Ok(None) => {}
            Err(_) => deadlines.push(Duration::from_secs(60)),
        }
        deadlines.extend(self.waiting_for_handoff.values().map(|(_, expires)| {
            Duration::from_secs(expires.saturating_sub(wall_now).max(0) as u64)
        }));
        for job in self.jobs.values() {
            if job.worker.is_some() {
                if job.termination_requested {
                    continue;
                }
                if let Some(state) = &job.finalization {
                    if !state.termination_requested {
                        deadlines.push(
                            WORKER_EXIT_GRACE.saturating_sub(now.duration_since(state.began)),
                        );
                    }
                } else {
                    if let Some(at) = job.cancel_at {
                        deadlines
                            .push(Duration::from_secs(30).saturating_sub(now.duration_since(at)));
                    }
                    let timeout = job
                        .prepared
                        .as_ref()
                        .and_then(|prepared| prepared.binding.spec.as_ref())
                        .map_or(60, |s| s.execution_timeout_seconds + 60);
                    deadlines.push(
                        Duration::from_secs(timeout)
                            .saturating_sub(now.duration_since(job.started)),
                    );
                }
            } else {
                deadlines.extend(job.recovery_wait(now));
            }
        }
        deadlines.into_iter().min()
    }
}
