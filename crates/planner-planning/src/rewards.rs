//! Mission page evidence is independent of activity full-clear and shop gates.
use crate::{
    Result, graph_assets, invalid,
    private_graph::{self, Nodes},
    shop::{MissionPageSource, ShopPlan, fingerprint},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
pub const CLAIM_TEXT: [&str; 2] = ["一键领取", "键领取"];
pub fn valid_roi(roi: [u32; 4]) -> bool {
    roi[2] > 0
        && roi[3] > 0
        && roi[0].checked_add(roi[2]).is_some_and(|x| x <= 1280)
        && roi[1].checked_add(roi[3]).is_some_and(|y| y <= 720)
}
pub fn reward_roi_key(plan: &ShopPlan) -> String {
    fingerprint(
        &json!({"revision":1,"viewport":[1280,720],"activity_id":plan.activity_id,"available_from":plan.available_from,"available_until":plan.available_until,"navigation_revision":plan.navigation_revision,"source":plan.navigation_assets.source}),
    )
}
pub fn roi_from_match(text: &str, rect: [u32; 4]) -> Option<[u32; 4]> {
    if !CLAIM_TEXT.contains(&text) || !valid_roi(rect) {
        return None;
    }
    let [x, y, w, h] = rect;
    let px = 8.max(w / 4);
    let py = 8.max(h / 2);
    let left = x.saturating_sub(px);
    let top = y.saturating_sub(py);
    let right = 1280.min(x + w + px);
    let bottom = 720.min(y + h + py);
    Some([left, top, right - left, bottom - top])
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RewardMarker {
    pub activity_id: String,
    pub navigation: String,
    pub available_from: i64,
    pub available_until: i64,
    pub navigation_revision: String,
    pub page_source: MissionPageSource,
    pub claim_roi_key: String,
}
impl RewardMarker {
    pub fn validate(&self) -> Result<()> {
        let suffix = self
            .navigation
            .strip_prefix("Planner@Rewards")
            .ok_or_else(|| invalid("reward private namespace"))?;
        if suffix.is_empty()
            || !suffix.bytes().all(|b| b.is_ascii_digit())
            || self.activity_id.is_empty()
            || self.navigation_revision.is_empty()
            || self.available_from >= self.available_until
            || self.page_source.table != "activity_table.missionData"
            || self.page_source.activity_id != self.activity_id
            || self.page_source.mission_ids.is_empty()
            || self.page_source.mission_ids.iter().any(|s| s.is_empty())
            || self.page_source.catalog_commit.len() != 40
            || !self
                .page_source
                .catalog_commit
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            || self.claim_roi_key.len() != 64
            || !self
                .claim_roi_key
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(invalid("invalid activity reward source identity or window"));
        }
        Ok(())
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RewardTask {
    pub name: String,
    #[serde(rename = "type")]
    pub task_type: String,
    pub params: Value,
    pub marker: RewardMarker,
}
pub fn reward_task(plan: &ShopPlan, index: usize) -> Result<(RewardTask, Nodes)> {
    if plan.mission_texts.is_empty() {
        return Err(invalid(
            "activity mission page has no game-data text anchors",
        ));
    }
    let prefix = format!("Planner@Rewards{index}");
    let n = |s: &str| format!("{prefix}@{s}");
    let mut nodes = crate::shop::shop_navigation(plan, &prefix, true)?;
    let entries: Vec<_> = nodes
        .keys()
        .filter(|name| name.starts_with(&n("Entry")))
        .cloned()
        .collect();
    let mut after_entry = vec![n("MissionReady")];
    after_entry.extend(entries.iter().cloned());
    let patches = graph_assets::nodes(
        "reward-navigation",
        &prefix,
        json!({"after_entry":after_entry}),
    );
    let patch = |node: &mut Value, key: &str| {
        node.as_object_mut()
            .unwrap()
            .extend(patches[key].as_object().unwrap().clone());
    };
    for key in ["Home", "TerminalReady", "OpenOcr", "OpenTemplate"] {
        patch(nodes.get_mut(&n(key)).unwrap(), key);
    }
    let mut direct = vec![n("MissionReady")];
    for entry in &entries {
        let node = nodes.get_mut(entry).unwrap();
        patch(node, "Entry");
        let mut candidate = node.clone();
        patch(&mut candidate, "DirectEntry");
        let name = n(&format!("DirectEntry{}", direct.len()));
        direct.push(name.clone());
        nodes.insert(name, candidate);
    }
    // Probe the activity-specific entry and the mission page before going home.
    let home = nodes[&n("ToHome")].clone();
    nodes.insert(n("HomeRoute"), home);
    direct.push(n("HomeRoute"));
    nodes.get_mut(&n("ToHome")).unwrap()["next"] = json!(direct);
    nodes.remove(&n("ShopReady"));
    nodes.remove(&n("Direct"));
    nodes.remove(&n("DirectMiss"));
    let keys = entries
        .iter()
        .map(|s| s[prefix.len() + 1..].to_string())
        .collect::<Vec<_>>();
    nodes.extend(private_graph::prefix(
        private_graph::page(&prefix, "MissionReady", &keys, "FromActivity"),
        &prefix,
    ));
    nodes.extend(private_graph::prefix(
        graph_assets::nodes(
            "rewards",
            &prefix,
            json!({"mission_texts":plan.mission_texts}),
        ),
        &prefix,
    ));
    if let Some(roi) = plan.claim_roi {
        if !valid_roi(roi) {
            return Err(invalid("invalid cached activity claim ROI"));
        }
        let mut controls = nodes[&n("MissionControls")].clone();
        controls["roi"] = json!(roi);
        patch(&mut controls, "CachedControls");
        nodes.insert(n("CachedControls"), controls);
        let mut claim = nodes[&n("Claim")].clone();
        claim["roi"] = json!(roi);
        nodes.insert(n("CachedClaim"), claim);
        let mission_ready = nodes.get_mut(&n("MissionReady")).unwrap();
        let next = mission_ready
            .as_object_mut()
            .unwrap()
            .entry("next")
            .or_insert_with(|| json!([]));
        next.as_array_mut()
            .unwrap()
            .insert(0, json!(n("CachedControls")));
    }
    let marker = RewardMarker {
        activity_id: plan.activity_id.clone(),
        navigation: prefix.clone(),
        available_from: plan.available_from,
        available_until: plan.available_until,
        navigation_revision: plan.navigation_revision.clone(),
        page_source: plan.mission_page_source.clone(),
        claim_roi_key: reward_roi_key(plan),
    };
    marker.validate()?;
    Ok((
        RewardTask {
            name: format!("{}:missions", plan.key),
            task_type: "Custom".into(),
            params: json!({"task_names":[n("ToHome")],"activity_reward":marker}),
            marker,
        },
        nodes,
    ))
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RewardNodeEvidence {
    pub node: String,
    pub reference: String,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RewardOutcome {
    Collected,
    NoClaim,
    Locked,
    Incomplete,
    Unknown,
}
/// NoClaim is a normal page outcome and never certifies all missions complete.
pub fn reduce_reward_evidence(
    marker: &RewardMarker,
    nodes: &[RewardNodeEvidence],
    now: i64,
) -> Result<RewardOutcome> {
    marker.validate()?;
    if !(marker.available_from..marker.available_until).contains(&now) {
        return Ok(RewardOutcome::Unknown);
    }
    let prefix = format!("{}@", marker.navigation);
    let mut page = false;
    let mut claim = false;
    let mut outcome = RewardOutcome::Unknown;
    for event in nodes {
        if event.reference.is_empty() {
            continue;
        }
        let Some(name) = event.node.strip_prefix(&prefix) else {
            continue;
        };
        match name {
            "MissionReady" => page = true,
            "Claim" | "CachedClaim" if page => claim = true,
            "Received" if page && claim => outcome = RewardOutcome::Collected,
            "NoClaim" if page && outcome != RewardOutcome::Collected => {
                outcome = RewardOutcome::NoClaim
            }
            "Locked" if page && outcome != RewardOutcome::Collected => {
                outcome = RewardOutcome::Locked
            }
            "Incomplete" if page && outcome != RewardOutcome::Collected => {
                outcome = RewardOutcome::Incomplete
            }
            _ => {}
        }
    }
    Ok(outcome)
}
impl RewardTask {
    pub fn validate(&self) -> Result<()> {
        self.marker.validate()?;
        let expected = json!([format!("{}@ToHome", self.marker.navigation)]);
        if self.task_type != "Custom"
            || self.params.get("task_names") != Some(&expected)
            || self.params.get("activity_reward")
                != Some(
                    &serde_json::to_value(&self.marker)
                        .map_err(|_| invalid("reward marker JSON"))?,
                )
        {
            return Err(invalid("reward task entry and source marker do not match"));
        }
        Ok(())
    }
}
