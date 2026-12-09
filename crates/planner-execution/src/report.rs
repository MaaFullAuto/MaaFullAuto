//! Fixed-path attempt-bound business report, published before the protocol Result.
use crate::{ExecutionOutcome, Result, invalid, resources::hash};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, OpenOptions},
    io::{Read, Write},
    path::Path,
};
const LIMIT: usize = 32 * 1024 * 1024;
const FINAL: &str = "business-outcome.json";
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    attempt_id: String,
    sha256: String,
    outcome: ExecutionOutcome,
}
/// The caller owns a fresh private attempt root and must not release it until worker exit.
pub fn publish_outcome(root: &Path, outcome: &ExecutionOutcome) -> Result<()> {
    planner_runtime::cache::reject_reparse(root)?;
    if !root.is_absolute() || !root.is_dir() || outcome.attempt_id.is_empty() {
        return Err(invalid("private report root and attempt required"));
    }
    let destination = root.join(FINAL);
    if destination.exists() {
        return Err(invalid("business report already published"));
    }
    let envelope = Envelope {
        attempt_id: outcome.attempt_id.clone(),
        sha256: hash(&serde_json::to_vec(outcome)?),
        outcome: outcome.clone(),
    };
    let data = serde_json::to_vec(&envelope)?;
    if data.len() > LIMIT {
        return Err(invalid("business report byte budget"));
    }
    let pending = root.join("business-outcome.pending");
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&pending)?;
    file.write_all(&data)?;
    file.sync_all()?;
    drop(file);
    planner_runtime::cache::reject_reparse(root)?;
    fs::rename(pending, &destination)?;
    // Flush final file metadata/content before announcing Result to the parent.
    OpenOptions::new()
        .read(true)
        .write(true)
        .open(destination)?
        .sync_all()?;
    Ok(())
}
/// Parent calls after protocol Result and actual child exit, retaining its admitted root.
/// A checksum is integrity evidence inside the private attempt, not an external trust token.
pub fn read_outcome(root: &Path, expected_attempt: &str) -> Result<ExecutionOutcome> {
    planner_runtime::cache::reject_reparse(root)?;
    if !root.is_absolute() || expected_attempt.is_empty() {
        return Err(invalid("report identity required"));
    }
    let path = root.join(FINAL);
    planner_runtime::cache::reject_reparse(&path)?;
    let mut bytes = vec![];
    fs::File::open(path)?
        .take((LIMIT + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > LIMIT {
        return Err(invalid("business report byte budget"));
    }
    let envelope: Envelope = serde_json::from_slice(&bytes)?;
    if envelope.attempt_id != expected_attempt
        || envelope.outcome.attempt_id != expected_attempt
        || envelope.sha256 != hash(&serde_json::to_vec(&envelope.outcome)?)
    {
        return Err(invalid("business report attempt/checksum differs"));
    }
    Ok(envelope.outcome)
}
