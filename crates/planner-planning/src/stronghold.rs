use crate::{
    graph_assets,
    private_graph::{self, Nodes, prefix},
};
use serde_json::json;

pub const NAMESPACE: &str = "Planner@Stronghold";

pub fn navigation() -> Nodes {
    let mut nodes = private_graph::home(NAMESPACE);
    nodes.extend(graph_assets::nodes("stronghold", NAMESPACE, json!({})));
    prefix(nodes, NAMESPACE)
}
