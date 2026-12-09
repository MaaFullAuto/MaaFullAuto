//! MaaCore task payloads. Each constructor describes one native use before the
//! frozen account/schedule overrides are applied at submission.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::Path;

pub const CUSTOM_INFRAST_MODE: i64 = 10000;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Task {
    pub name: String,
    pub params: Value,
}

impl Task {
    pub fn new(name: impl Into<String>, params: Value) -> Self {
        Self {
            name: name.into(),
            params,
        }
    }

    pub fn validate(&self) -> Result<(), &'static str> {
        if self.name == "Depot" {
            return Err("Planner uses Skland for inventory; the native Depot task is disabled");
        }
        if self.name.trim().is_empty() || !self.params.is_object() {
            return Err("Core task requires a type and object params");
        }
        Ok(())
    }

    pub fn custom(entry: &str) -> Self {
        Self::new("Custom", json!({"task_names": [entry]}))
    }

    /// Run the selected, already-navigated stage once. Copy only the medicine setting
    /// from the caller. Native Fight overrides are applied at submission.
    pub fn reopen_proxy(&self) -> Self {
        let mut params = json!({"times": 1});
        if let Some(medicine) = self.params.get("medicine") {
            params["medicine"] = medicine.clone();
        }
        Self::new("Fight", params)
    }

    pub fn processing_infrast(filename: &Path) -> Self {
        Self::new(
            "Infrast",
            json!({
                "mode": CUSTOM_INFRAST_MODE,
                "facility": ["Processing"],
                "filename": filename,
            }),
        )
    }

    pub fn activity_copilot(filename: &str, stage: &str, raid: bool, formation: bool) -> Self {
        let mut params = json!({
            "copilot_list": [copilot_list_entry(0, filename, stage, raid.then_some(true))],
            "use_sanity_potion": true,
        });
        if formation {
            params["formation"] = true.into();
        }
        Self::new("Copilot", params)
    }

    pub fn annihilation_rescue(filename: &str) -> Self {
        Self::new("Copilot", json!({"filename": filename, "formation": true}))
    }
}

pub fn copilot_list_entry(id: usize, filename: &str, stage: &str, raid: Option<bool>) -> Value {
    let mut entry = json!({"id": id, "filename": filename, "nav_name_override": stage});
    if let Some(raid) = raid {
        entry["is_raid"] = raid.into();
    }
    entry
}
