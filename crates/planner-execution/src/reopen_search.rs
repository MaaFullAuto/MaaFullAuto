//! A query binds a public Copilot lookup to an admitted stage.
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Query {
    pub attempt_id: String,
    pub index: usize,
    pub stage_id: String,
    pub raid: bool,
}
