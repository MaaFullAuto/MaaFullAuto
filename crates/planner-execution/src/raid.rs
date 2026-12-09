//! Observe the rightmost completion badge on a selected EX/S stage, before battle.
//! Navigation is a bounded Custom task. An unrecognized badge never authorizes battle.
use crate::{
    EvidenceRef, Result,
    driver::{Driver, completed},
    evidence::NodeObservation,
    resources,
};
use planner_planning::{clearance::ClearanceTarget, daily::Attachment, private_graph::Nodes};
use planner_runtime::core::Task;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{collections::BTreeMap, fs, io::Write};

pub const BADGE_ROI: [u32; 4] = [1186, 82, 60, 66];
const WHITE: &[u8] = include_bytes!("../assets/custom-maa-planner/raid-completed.png");
const GRAY: &[u8] = include_bytes!("../assets/custom-maa-planner/raid-incomplete.png");
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Completion {
    Completed,
    Incomplete,
    Unknown,
}

/// The bundled Custom resource owns navigation and visual recognition.
pub fn nodes(prefix: &str, code: &str) -> Nodes {
    let mut nodes: Nodes = serde_json::from_str(
        &include_str!("../assets/raid-completion.json")
            .replace("Planner@Raid@", &format!("{prefix}@")),
    )
    .expect("bundled raid Custom resource");
    for name in ["ClickStageName", "ClickedCorrectStage"] {
        nodes.get_mut(&format!("{prefix}@{name}")).unwrap()["text"] = json!([code]);
    }
    nodes
}
fn attachments() -> BTreeMap<String, Attachment> {
    BTreeMap::from([
        (
            "custom-maa-planner-raid-completed.png".into(),
            Attachment::Png(WHITE.to_vec()),
        ),
        (
            "custom-maa-planner-raid-incomplete.png".into(),
            Attachment::Png(GRAY.to_vec()),
        ),
    ])
}
fn decision<'a>(
    nodes: &'a [NodeObservation],
    prefix: &str,
    code: &str,
) -> Option<(Completion, &'a NodeObservation, &'a NodeObservation)> {
    let (header_index, header) = nodes.iter().enumerate().find(|(_, node)| {
        (["ConfirmStage", "ClickedCorrectStage"]
            .iter()
            .any(|name| node.node == *name || node.node == format!("{prefix}@{name}")))
            && node.result.as_ref().and_then(|v| v["text"].as_str()) == Some(code)
    })?;
    let mut outcomes = nodes.iter().enumerate().filter_map(|(index, node)| {
        // Core 6.22 reports leaf names; the observation is already scoped by task ID.
        let name = node
            .node
            .strip_prefix(&format!("{prefix}@"))
            .unwrap_or(&node.node);
        let result = match name {
            "Completed" => Completion::Completed,
            "Incomplete" => Completion::Incomplete,
            "Unknown" => Completion::Unknown,
            _ => return None,
        };
        Some((index, result, node))
    });
    let (index, result, proof) = outcomes.next()?;
    if index <= header_index || outcomes.next().is_some() {
        return None;
    }
    Some((result, header, proof))
}
pub fn observe(
    driver: &mut Driver<'_>,
    target: &ClearanceTarget,
    business: &str,
) -> Result<(Completion, Vec<EvidenceRef>)> {
    let identity =
        resources::hash(format!("{}:{}", target.target.stage_id, target.target.code).as_bytes());
    let prefix = format!("Planner@Raid{}", &identity[..12]);
    driver.install_phase(
        &format!("raid-{}", &identity[..12]),
        &nodes(&prefix, &target.target.code),
        &attachments(),
    )?;
    let observation = driver.perform(
        Task::custom(&format!("{prefix}@Begin")),
        business,
        crate::evidence::TaskGoal::Ordinary,
    )?;
    let Some((result, header, proof)) = decision(&observation.nodes, &prefix, &target.target.code)
        .filter(|_| completed(&observation))
    else {
        return Ok((Completion::Unknown, vec![]));
    };
    let image = driver.image_png()?;
    // Archive the actual Core screenshot and decision alongside the callback proof.
    let root = driver.observation_directory(&format!("raid-observation-{}", &identity[..12]))?;
    let screenshot = root.join("selected-stage.png");
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&screenshot)?;
    file.write_all(&image)?;
    file.sync_all()?;
    let receipt = json!({"stage_id":target.target.stage_id,"code":target.target.code,"is_raid":true,"completion":result,"screenshot_sha256":resources::hash(&image),"badge_roi":BADGE_ROI,"stage_evidence":header.reference,"badge_evidence":proof.reference,"recognizer":"Core Custom RGBCount"});
    fs::write(
        root.join("observation.json"),
        serde_json::to_vec_pretty(&receipt)?,
    )?;
    Ok((
        result,
        vec![
            header.reference.clone(),
            proof.reference.clone(),
            EvidenceRef {
                log: root.join("observation.json").to_string_lossy().into_owned(),
                line: 1,
                observed_at_ms: proof.reference.observed_at_ms,
            },
        ],
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn callback(name: &str, text: Option<&str>) -> NodeObservation {
        NodeObservation {
            node: format!("Planner@TestRaid@{name}"),
            reference: EvidenceRef {
                log: "callbacks.jsonl".into(),
                line: 1,
                observed_at_ms: 0,
            },
            result: text.map(|text| json!({"text":text})),
        }
    }
    #[test]
    fn require_one_core_decision_after_correct_stage_confirmation() {
        for (name, expected) in [
            ("Completed", Completion::Completed),
            ("Incomplete", Completion::Incomplete),
            ("Unknown", Completion::Unknown),
        ] {
            let nodes = [
                callback("ConfirmStage", Some("TL-EX-1")),
                callback(name, None),
            ];
            assert_eq!(
                decision(&nodes, "Planner@TestRaid", "TL-EX-1").unwrap().0,
                expected
            );
        }
        let leaf_nodes = [
            callback("ConfirmStage", Some("TL-EX-1")),
            callback("Completed", None),
        ]
        .map(|mut node| {
            node.node = node.node.rsplit('@').next().unwrap().to_string();
            node
        });
        assert_eq!(
            decision(&leaf_nodes, "Planner@TestRaid", "TL-EX-1")
                .unwrap()
                .0,
            Completion::Completed
        );
        for nodes in [
            vec![
                callback("ConfirmStage", Some("WRONG")),
                callback("Completed", None),
            ],
            vec![callback("ConfirmStage", Some("TL-EX-1"))],
            vec![
                callback("Completed", None),
                callback("ConfirmStage", Some("TL-EX-1")),
            ],
            vec![
                callback("ConfirmStage", Some("TL-EX-1")),
                callback("Completed", None),
                callback("Incomplete", None),
            ],
        ] {
            assert!(decision(&nodes, "Planner@TestRaid", "TL-EX-1").is_none());
        }
    }
    #[test]
    fn custom_graph_only_selects_stage_and_never_starts_a_battle() {
        let graph = nodes("Planner@TestRaid", "TL-EX-1");
        assert_eq!(
            graph["Planner@TestRaid@ClickedCorrectStage"]["text"],
            json!(["TL-EX-1"])
        );
        assert_eq!(
            graph["Planner@TestRaid@ClickedCorrectStage"]["next"],
            json!([
                "Planner@TestRaid@Completed",
                "Planner@TestRaid@Incomplete",
                "Planner@TestRaid@Unknown"
            ])
        );
        for name in ["Completed", "Incomplete"] {
            let node = &graph[&format!("Planner@TestRaid@{name}")];
            assert_eq!(node["method"], "RGBCount");
            assert_eq!(node["pureColor"], false);
            assert!(node["colorScales"].is_array());
            let filename = node["template"].as_str().unwrap();
            assert!(
                attachments().contains_key(filename.strip_prefix("custom-maa-planner/").unwrap())
            );
            assert_eq!(node["next"], json!([]));
        }
        let text = serde_json::to_string(&graph).unwrap();
        for forbidden in [
            "BattleStartPre\"",
            "ChangeToRaidDifficulty",
            "Copilot",
            "FightBegin",
        ] {
            assert!(!text.contains(forbidden));
        }
    }
}
