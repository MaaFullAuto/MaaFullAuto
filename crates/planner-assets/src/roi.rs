//! Optional recognition artifacts. Cache failures cannot revise completed business results.
use crate::{Result, invalid, safe};
pub use planner_planning::rewards::reward_roi_key;
use planner_planning::rewards::{roi_from_match, valid_roi};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{fs, path::Path};
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Artifact {
    key: String,
    revision: u32,
    viewport: [u32; 2],
    roi: [u32; 4],
    activity_id: String,
}
fn key_valid(key: &str) -> bool {
    key.len() == 64
        && key
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
/// Absence, corruption or an inaccessible optional cache always means full-frame fallback.
pub fn load(cache: &Path, key: &str) -> Option<[u32; 4]> {
    if !key_valid(key) {
        return None;
    }
    let path = cache.join("activity-roi").join(format!("{key}.json"));
    safe::no_links(&path).ok()?;
    if path.metadata().ok()?.len() > 8192 {
        return None;
    }
    let value: Artifact = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
    (value.key == key
        && value.revision == 1
        && value.viewport == [1280, 720]
        && valid_roi(value.roi))
    .then_some(value.roi)
}
#[derive(Debug, Clone, Default)]
pub struct Discovery {
    pub page_verified: bool,
    pub roi: Option<[u32; 4]>,
}
impl Discovery {
    /// Caller must bind task ID and private prefix to its admitted reward marker.
    pub fn callback(&mut self, node: &str, result: &Value) {
        if node == "MissionReady" {
            self.page_verified = true;
            return;
        }
        if !self.page_verified
            || !matches!(
                node,
                "MissionControls" | "CachedControls" | "Claim" | "CachedClaim"
            )
        {
            return;
        }
        let Some(text) = result["text"].as_str() else {
            return;
        };
        let Ok(rect) = serde_json::from_value::<[u32; 4]>(result["rect"].clone()) else {
            return;
        };
        if let Some(roi) = roi_from_match(text, rect) {
            self.roi = Some(roi);
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveOutcome {
    Saved,
    Unchanged,
    CacheError(String),
}
/// Returns a separate maintenance outcome, never an execution/business error.
pub fn save(cache: &Path, key: &str, activity: &str, discovery: &Discovery) -> SaveOutcome {
    if !key_valid(key) || !discovery.page_verified || !discovery.roi.is_some_and(valid_roi) {
        return SaveOutcome::Unchanged;
    }
    match write(cache, key, activity, discovery.roi.unwrap()) {
        Ok(()) => SaveOutcome::Saved,
        Err(e) => SaveOutcome::CacheError(e.to_string()),
    }
}
fn write(cache: &Path, key: &str, activity: &str, roi: [u32; 4]) -> Result<()> {
    if activity.is_empty() {
        return Err(invalid("ROI activity missing"));
    }
    let root = cache.join("activity-roi");
    let _lock = safe::lock(&root)?;
    let path = root.join(format!("{key}.json"));
    safe::no_links(&path)?;
    let file = tempfile::Builder::new()
        .prefix(".roi-")
        .tempfile_in(&root)?;
    let artifact = Artifact {
        key: key.into(),
        revision: 1,
        viewport: [1280, 720],
        roi,
        activity_id: activity.into(),
    };
    fs::write(file.path(), serde_json::to_vec(&artifact)?)?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|e| e.error)?;
    Ok(())
}
