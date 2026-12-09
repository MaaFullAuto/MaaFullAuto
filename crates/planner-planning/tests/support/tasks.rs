use planner_core::config::{InventoryConfig, Schedule, Session, StockTarget, Task};
use serde::Deserialize;
use std::collections::BTreeMap;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fixture {
    tasks: Vec<Task>,
    #[serde(default)]
    session: Session,
    #[serde(default)]
    inventory: Option<InventoryConfig>,
}

/// Exercise individual native tasks and phase positions independently of the public business list.
pub fn schedule(tasks: &str) -> Schedule {
    let Fixture {
        tasks,
        session,
        inventory,
    } = toml::from_str(tasks).unwrap();
    let mut schedule = crate::support::scheme("['rewards']", "");
    schedule.tasks = tasks;
    schedule.session = session;
    schedule.inventory = inventory.unwrap_or_else(|| InventoryConfig {
        materials: BTreeMap::from([
            ("T2".into(), StockTarget::Count(100)),
            ("T3".into(), StockTarget::Count(100)),
            ("T4".into(), StockTarget::Count(20)),
            ("T5".into(), StockTarget::Count(10)),
        ]),
        ..Default::default()
    });
    schedule
}
