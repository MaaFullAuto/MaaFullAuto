//! Derived Core MatchTemplate nodes must bind a real base PNG explicitly.
use crate::{Result, graph_assets, invalid};
use serde_json::{Value, json};
use std::collections::BTreeMap;
pub type Nodes = BTreeMap<String, Value>;
pub fn home(prefix: &str) -> Nodes {
    graph_assets::nodes("home", prefix, json!({}))
}

pub fn page(prefix: &str, checkpoint: &str, entries: &[String], root: &str) -> Nodes {
    let mut candidates = vec![format!("@{checkpoint}")];
    candidates.extend(entries.iter().map(|key| format!("@{key}")));
    candidates.push("@BackToActivity".into());
    graph_assets::named_nodes(
        "page",
        prefix,
        json!({"candidates":candidates}),
        &[("Root", root)],
    )
}

/// Enter the SideStory landing page using the two Core entry candidates.
pub fn entry(prefix: &str, key: &str, name: &str, labels: &[String], next: Vec<String>) -> Nodes {
    let mut text = vec![name.to_string()];
    for label in labels {
        if !text.contains(label) {
            text.push(label.clone());
        }
    }
    graph_assets::named_nodes(
        "entry",
        prefix,
        json!({"text":text,"next":next}),
        &[("Root", key)],
    )
}
pub fn prefix(nodes: Nodes, prefix: &str) -> Nodes {
    nodes
        .into_iter()
        .map(|(k, v)| (format!("{prefix}@{k}"), v))
        .collect()
}
pub fn merge(into: &mut Nodes, nodes: &Nodes) -> Result<()> {
    for (k, v) in nodes {
        if into.get(k).is_some_and(|old| old != v) {
            return Err(invalid(format!("conflicting private node {k}")));
        }
        into.insert(k.clone(), v.clone());
    }
    Ok(())
}

/// File names organize the overlay; all node names and graph edges remain unchanged.
pub fn grouped(nodes: Nodes) -> BTreeMap<String, Nodes> {
    let mut groups = BTreeMap::<String, Nodes>::new();
    for (name, node) in nodes {
        let group = if name.starts_with("Planner@Rescue") {
            "annihilation"
        } else if name.starts_with("Planner@GameResources") {
            "game-resources"
        } else if name.starts_with("Planner@Processing") {
            "processing"
        } else if name.starts_with("Planner@Raid") && !name.starts_with("Planner@RaidProbe") {
            "raid"
        } else if matches!(
            name.rsplit('@').next().unwrap_or(""),
            "Home"
                | "FromAnnihilation"
                | "Back"
                | "RecoverDefeat"
                | "RecoverSettlement"
                | "DismissSettlement"
                | "ToHome"
        ) {
            "common"
        } else if [
            "Planner@Clearance",
            "Planner@Reopen",
            "Planner@Story",
            "Planner@RaidProbe",
            "Planner@Shop",
            "Planner@Rewards",
        ]
        .iter()
        .any(|prefix| name.starts_with(prefix))
        {
            "sidestory"
        } else {
            "custom"
        };
        groups.entry(group.into()).or_default().insert(name, node);
    }
    if groups.is_empty() {
        groups.insert("custom".into(), Nodes::new());
    }
    groups
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grouped_export_keeps_all_nodes_and_cross_file_edges() {
        let nodes = BTreeMap::from([
            (
                "Planner@Clearance123@Start".into(),
                json!({"next":["Planner@Clearance123@ToHome"]}),
            ),
            (
                "Planner@Clearance123@ToHome".into(),
                json!({"algorithm":"JustReturn"}),
            ),
            (
                "Planner@Raid123@Completed".into(),
                json!({"algorithm":"MatchTemplate"}),
            ),
        ]);
        let grouped = grouped(nodes.clone());
        assert!(grouped.contains_key("sidestory"));
        assert!(grouped.contains_key("common"));
        assert!(grouped.contains_key("raid"));
        let flattened: Nodes = grouped.into_values().flatten().collect();
        assert_eq!(flattened, nodes);
        assert_eq!(super::grouped(Nodes::new())["custom"], Nodes::new());
    }

    #[test]
    fn home_recovery_closes_annihilation_overlay_before_returning() {
        let nodes = home("Planner@Test");
        let gate = &nodes["ToHome"]["next"];
        assert!(
            gate.as_array()
                .unwrap()
                .contains(&json!("Planner@Test@FromAnnihilation"))
        );
        let recovery = &nodes["FromAnnihilation"];
        assert_eq!(recovery["baseTask"], "FromAnnihilation");
        assert_eq!(recovery["template"], "AnnihilationReturnFlag.png");
        assert_eq!(recovery["next"], *gate);
        assert_eq!(recovery["maxTimes"], 2);
        for edge in ["sub", "onErrorNext", "exceededNext", "reduceOtherTimes"] {
            assert_eq!(recovery[edge], json!([]));
        }
    }
}
