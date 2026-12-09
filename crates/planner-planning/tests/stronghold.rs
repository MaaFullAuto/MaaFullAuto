use planner_core::config::workspace::{DEFAULT_CONFIG, Documents};
use planner_planning::{
    daily::{DailyInputs, FrozenSources, build_daily_plan},
    stronghold::NAMESPACE,
};
use std::{collections::BTreeMap, path::Path};

#[test]
fn a_stronghold_scheme_uses_native_score_mode_with_a_badge_override() {
    for (policy, mode) in [
        ("", "score"),
        ("[schemes.core.StrongholdProtocol]\nmode='badge'", "badge"),
    ] {
        let docs = Documents {
            daemon: DEFAULT_CONFIG.into(),
            accounts: BTreeMap::from([(
                "fixture".into(),
                format!(
                    "name='fixture'\n[[schemes]]\nid='test'\ntasks=['stronghold_protocol','rewards']\n{policy}"
                ),
            )]),
        };
        let config = docs.compile(Path::new("config.toml")).unwrap();
        let plan = build_daily_plan(
            &config.schedules[0],
            2000,
            &FrozenSources::default(),
            DailyInputs::default(),
        )
        .unwrap();
        assert_eq!(
            plan.tasks
                .iter()
                .map(|task| task.task_type.as_str())
                .collect::<Vec<_>>(),
            ["StartUp", "StrongholdProtocol", "Award", "CloseDown"]
        );
        assert_eq!(plan.tasks[1].params["runs"], 1);
        assert_eq!(plan.tasks[1].params["attempts"], 1);
        assert_eq!(
            plan.core
                .get("StrongholdProtocol", "mode")
                .unwrap_or(&plan.tasks[1].params["mode"]),
            mode,
        );
        assert_eq!(
            plan.resource_tasks[&format!("{NAMESPACE}@Ready")]["action"],
            "DoNothing"
        );
        assert!(
            plan.resource_tasks
                .keys()
                .all(|name| name.starts_with(&format!("{NAMESPACE}@")))
        );
    }
}
