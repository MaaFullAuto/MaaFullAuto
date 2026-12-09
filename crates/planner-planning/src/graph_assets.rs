//! Private Core task fragments, validated as a set before planning.
use crate::{Error, Result, private_graph::Nodes};
use serde::de::{Deserialize, Deserializer, Error as _, MapAccess, Visitor};
use serde_json::{Map, Value, json};
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    fmt, fs,
    io::{ErrorKind, Read},
    path::Path,
    sync::{Arc, LazyLock},
};

macro_rules! assets {
    ($($name:literal),+ $(,)?) => {
        &[$(($name, include_str!(concat!("../graphs/", $name, ".json")))),+]
    };
}

const GRAPHS: &[(&str, &str)] = assets![
    "home",
    "page",
    "entry",
    "terminal",
    "shop",
    "shop-entry",
    "rewards",
    "reward-navigation",
    "clearance",
    "reopen",
    "story",
    "processing",
    "processing-recipe",
    "rescue",
    "sss",
    "stronghold",
];
const TEMPLATES: &str = "task-templates";
const MAX_BYTES: usize = 1024 * 1024;
const EDGE_LISTS: &[&str] = &[
    "next",
    "sub",
    "onErrorNext",
    "exceededNext",
    "reduceOtherTimes",
];

static BUILTIN: LazyLock<GraphAssets> =
    LazyLock::new(|| GraphAssets::read(None).expect("built-in graph assets must pass validation"));
thread_local! {
    static ACTIVE: RefCell<Option<GraphAssets>> = const { RefCell::new(None) };
}

#[derive(Clone, Debug)]
pub struct GraphAssets(Arc<AssetSet>);

#[derive(Debug)]
struct AssetSet {
    graphs: BTreeMap<&'static str, Nodes>,
    templates: Map<String, Value>,
}

impl Default for GraphAssets {
    fn default() -> Self {
        BUILTIN.clone()
    }
}

impl GraphAssets {
    /// Read a complete snapshot. Missing individual files use the embedded version.
    /// An invalid, unreadable or non-regular override is a planning error.
    pub fn load(directory: Option<&Path>) -> Result<Self> {
        match directory {
            None => Ok(Self::default()),
            Some(path) if path.is_absolute() && path.is_dir() => Self::read(Some(path)),
            Some(path) => Err(Error::GraphAsset(format!(
                "graph_overrides must be an existing absolute directory: {}",
                path.display()
            ))),
        }
    }

    fn read(directory: Option<&Path>) -> Result<Self> {
        let (templates, location) = read_asset(
            directory,
            TEMPLATES,
            include_str!("../graphs/task-templates.json"),
        )?;
        let defaults = parse_map(TEMPLATES, include_str!("../graphs/task-templates.json"))?;
        let templates = parse_map(&location, &templates)?;
        require_nodes(&location, &defaults, &templates)?;
        for (base, value) in &templates {
            validate_templates(&location, base, value)?;
        }
        let templates = templates.into_iter().collect();
        let mut graphs = BTreeMap::new();
        for &(name, embedded) in GRAPHS {
            let (source, location) = read_asset(directory, name, embedded)?;
            let defaults = parse_nodes(name, embedded)?;
            let nodes = parse_nodes(&location, &source)?;
            require_nodes(&location, &defaults, &nodes)?;
            let bindings = sample_bindings(name);
            for (key, value) in &nodes {
                let node = node_object(&location, key, value)?;
                let original = node_object(&location, key, &defaults[key])?;
                validate_references(&location, name, key, node, original, &nodes)?;
                for (field, value) in node {
                    let mut parameters = Vec::new();
                    collect_parameters(value, &mut parameters);
                    if !parameters.is_empty() {
                        let mut allowed = Vec::new();
                        if let Some(value) = original.get(field) {
                            collect_parameters(value, &mut allowed);
                        }
                        if parameters != allowed || !same_binding_shape(value, &original[field]) {
                            return Err(field_error(
                                &location,
                                key,
                                field,
                                "invalid parameter placement",
                            ));
                        }
                    }
                }
                let resolved = bind(value, &bindings, &location, key)?;
                let fields = node_object(&location, key, &resolved)?;
                validate_fields(&location, key, fields)?;
            }
            validate_inheritance(&location, &nodes)?;
            graphs.insert(name, nodes);
        }
        Ok(Self(Arc::new(AssetSet { graphs, templates })))
    }

    /// Apply the snapshot for a synchronous planning call, including nested helpers.
    /// The previous selection is restored on exit, also during unwinding.
    pub fn with<R>(&self, plan: impl FnOnce() -> R) -> R {
        struct Restore(Option<GraphAssets>);
        impl Drop for Restore {
            fn drop(&mut self) {
                ACTIVE.replace(self.0.take());
            }
        }
        let _restore = Restore(ACTIVE.replace(Some(self.clone())));
        plan()
    }

    fn instantiate(
        &self,
        name: &str,
        prefix: &str,
        bindings: &Value,
        aliases: &[(&str, &str)],
    ) -> Result<Nodes> {
        let qualify = |key: &str| {
            let alias = aliases.iter().find(|(from, _)| *from == key);
            format!("{prefix}@{}", alias.map_or(key, |(_, to)| *to))
        };
        let rewrite = |edge: &mut Value| {
            if let Some(key) = edge.as_str().and_then(|s| s.strip_prefix('@')) {
                *edge = json!(qualify(key));
            }
        };
        let mut nodes = Nodes::new();
        for (key, value) in &self.0.graphs[name] {
            let resolved = bind(value, bindings, name, key)?;
            let fields = node_object(name, key, &resolved)?;
            let mut node = Map::new();
            for (field, value) in fields {
                let mut value = value.clone();
                if field == "$inherit" {
                    let base = value.as_str().expect("validated Core base");
                    node.extend(inherit(base, &self.0.templates));
                    continue;
                }
                if field == "baseTask" {
                    rewrite(&mut value);
                } else if EDGE_LISTS.contains(&field.as_str()) {
                    for edge in value.as_array_mut().expect("validated task edges") {
                        rewrite(edge);
                    }
                }
                node.insert(field.clone(), value);
            }
            let alias = aliases.iter().find(|(from, _)| *from == key);
            nodes.insert(
                alias.map_or(key.as_str(), |(_, to)| *to).into(),
                node.into(),
            );
        }
        Ok(nodes)
    }
}

fn with_active<R>(f: impl FnOnce(&GraphAssets) -> R) -> R {
    ACTIVE.with_borrow(|active| f(active.as_ref().unwrap_or(&BUILTIN)))
}

pub(crate) fn nodes(name: &str, prefix: &str, bindings: Value) -> Nodes {
    named_nodes(name, prefix, bindings, &[])
}

pub(crate) fn named_nodes(
    name: &str,
    prefix: &str,
    bindings: Value,
    aliases: &[(&str, &str)],
) -> Nodes {
    with_active(|assets| assets.instantiate(name, prefix, &bindings, aliases))
        .expect("validated graph and planner-owned bindings")
}

fn inherit(base: &str, templates: &Map<String, Value>) -> Map<String, Value> {
    let mut node = Map::from_iter([("baseTask".into(), json!(base))]);
    if let Some(template) = templates.get(base) {
        node.insert("template".into(), template.clone());
    }
    node
}

fn read_limited(path: &Path) -> Result<Option<String>> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(Error::GraphAsset(format!(
                "graph asset {}: {error}",
                path.display()
            )));
        }
    };
    if !metadata.is_file() || metadata.len() > MAX_BYTES as u64 {
        return Err(Error::GraphAsset(format!(
            "graph asset {} must be a regular file no larger than {MAX_BYTES} bytes",
            path.display()
        )));
    }
    let mut data = String::new();
    fs::File::open(path)
        .and_then(|file| file.take(MAX_BYTES as u64 + 1).read_to_string(&mut data))
        .map_err(|error| Error::GraphAsset(format!("graph asset {}: {error}", path.display())))?;
    if data.len() > MAX_BYTES {
        return Err(Error::GraphAsset(format!(
            "graph asset {} exceeds byte limit",
            path.display()
        )));
    }
    Ok(Some(data))
}

fn read_asset(directory: Option<&Path>, name: &str, embedded: &str) -> Result<(String, String)> {
    if let Some(directory) = directory {
        let path = directory.join(format!("{name}.json"));
        if let Some(source) = read_limited(&path)? {
            return Ok((source, path.display().to_string()));
        }
    }
    Ok((embedded.into(), format!("built-in {name}.json")))
}

struct UniqueMap<T>(Vec<(String, T)>);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for UniqueMap<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct MapVisitor<T>(std::marker::PhantomData<T>);
        impl<'de, T: Deserialize<'de>> Visitor<'de> for MapVisitor<T> {
            type Value = UniqueMap<T>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a JSON object with unique keys")
            }

            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut seen = BTreeSet::new();
                let mut entries = Vec::new();
                while let Some((key, value)) = map.next_entry::<String, T>()? {
                    if !seen.insert(key.clone()) {
                        return Err(A::Error::custom(format!("duplicate key {key:?}")));
                    }
                    entries.push((key, value));
                }
                Ok(UniqueMap(entries))
            }
        }
        deserializer.deserialize_map(MapVisitor(std::marker::PhantomData))
    }
}

fn parse_map<T: for<'de> Deserialize<'de>>(
    location: &str,
    source: &str,
) -> Result<BTreeMap<String, T>> {
    let UniqueMap(entries) = serde_json::from_str(source.trim_start_matches('\u{feff}'))
        .map_err(|error| Error::GraphAsset(format!("graph asset {location}: {error}")))?;
    Ok(entries.into_iter().collect())
}

fn parse_nodes(location: &str, source: &str) -> Result<Nodes> {
    let nodes: BTreeMap<_, UniqueMap<Value>> = parse_map(location, source)?;
    Ok(nodes
        .into_iter()
        .map(|(key, fields)| (key, Value::Object(fields.0.into_iter().collect())))
        .collect())
}

fn require_nodes(location: &str, defaults: &Nodes, nodes: &Nodes) -> Result<()> {
    for key in defaults.keys() {
        if !nodes.contains_key(key) {
            return Err(Error::GraphAsset(format!(
                "graph asset {location}: missing required node {key}"
            )));
        }
    }
    for key in nodes.keys() {
        if !defaults.contains_key(key) {
            return Err(Error::GraphAsset(format!(
                "graph asset {location}: unknown node {key}"
            )));
        }
    }
    Ok(())
}

fn field_error(location: &str, node: &str, field: &str, reason: &str) -> crate::Error {
    Error::GraphAsset(format!("graph asset {location}: {node}.{field}: {reason}"))
}

fn node_object<'a>(location: &str, key: &str, node: &'a Value) -> Result<&'a Map<String, Value>> {
    node.as_object().ok_or_else(|| {
        Error::GraphAsset(format!(
            "graph asset {location}: node {key} must be an object"
        ))
    })
}

fn sample_bindings(name: &str) -> Value {
    match name {
        "page" => json!({"candidates":[]}),
        "entry" => json!({"text":["示例活动"],"next":[]}),
        "shop" => json!({"direct":["@ShopReady","@DirectMiss"],"shop_ready":["Shop.png"]}),
        "shop-entry" => json!({"template":"Entry.png","rect_move":[0,0,10,10]}),
        "rewards" => json!({"mission_texts":["示例任务描述"]}),
        "reward-navigation" => json!({"after_entry":["@MissionReady"]}),
        "clearance" => json!({"codes":["EV-1"],"region":"示例分区"}),
        "reopen" | "story" => json!({"code":"EV-1"}),
        "rescue" | "sss" => {
            json!({"stage":"示例关卡","buff":"示例定向导能元件","strategy":"优选策略"})
        }
        "processing-recipe" => json!({"name":"示例材料","template":"Material.png"}),
        _ => json!({}),
    }
}

fn shared_asset(name: &str) -> Option<&'static str> {
    match name {
        "shop-entry" => Some("shop"),
        "processing-recipe" => Some("processing"),
        "stronghold" => Some("home"),
        _ => None,
    }
}

fn collect_parameters<'a>(value: &'a Value, names: &mut Vec<&'a str>) {
    if let Some(name) = binding(value) {
        names.push(name);
    }
    if let Some(values) = value.as_array() {
        for value in values {
            collect_parameters(value, names);
        }
    } else if let Some(values) = value.as_object() {
        for value in values.values() {
            collect_parameters(value, names);
        }
    }
}

fn same_binding_shape(value: &Value, original: &Value) -> bool {
    value == original
        || matches!((value.as_array(), original.as_array()),
        (Some(values), Some(original)) if original.len() == 1
            && binding(&original[0]).is_some_and(|slot| values.iter().any(|value| binding(value) == Some(slot))))
}

fn binding(value: &Value) -> Option<&str> {
    value.as_str()?.strip_prefix("${")?.strip_suffix('}')
}

fn bind(value: &Value, bindings: &Value, location: &str, node: &str) -> Result<Value> {
    if let Some(name) = binding(value) {
        return bindings.get(name).cloned().ok_or_else(|| {
            Error::GraphAsset(format!(
                "graph asset {location}: {node}: unknown parameter ${{{name}}}"
            ))
        });
    }
    match value {
        Value::Array(values) => values
            .iter()
            .map(|v| bind(v, bindings, location, node))
            .collect(),
        Value::Object(values) => values
            .iter()
            .map(|(key, v)| Ok((key.clone(), bind(v, bindings, location, node)?)))
            .collect::<Result<Map<_, _>>>()
            .map(Value::Object),
        _ => Ok(value.clone()),
    }
}

fn references<'a>(field: &str, value: &'a Value) -> Vec<&'a str> {
    if EDGE_LISTS.contains(&field) {
        value
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect()
    } else {
        value.as_str().into_iter().collect()
    }
}

fn validate_references(
    location: &str,
    name: &str,
    key: &str,
    node: &Map<String, Value>,
    original: &Map<String, Value>,
    nodes: &Nodes,
) -> Result<()> {
    // Only graph fragments composed together may refer to one another.
    let shared = match name {
        "shop-entry" => &["ShopReady"][..],
        "reward-navigation" => &[
            "Terminal",
            "Open",
            "HomeRoute",
            "CachedClaim",
            "MissionControls",
            "Locked",
            "Incomplete",
            "NoClaim",
        ][..],
        "processing-recipe" => &["Scroll"][..],
        "stronghold" => &["ToHome"][..],
        _ => &[],
    };
    for field in EDGE_LISTS.iter().copied().chain(["baseTask", "$inherit"]) {
        let Some(value) = node.get(field) else {
            continue;
        };
        if binding(value).is_some() {
            if original.get(field) == Some(value) && EDGE_LISTS.contains(&field) {
                continue;
            }
            return Err(field_error(
                location,
                key,
                field,
                "unexpected task reference parameter",
            ));
        }
        let native = original
            .get(field)
            .map_or_else(Vec::new, |value| references(field, value));
        for edge in references(field, value) {
            let allowed = if let Some(target) = edge.strip_prefix('@') {
                field != "$inherit"
                    && (nodes.contains_key(target) || shared.contains(&target))
                    && (name != "reward-navigation"
                        || match target {
                            "DirectEntry" => false,
                            "CachedControls" | "CachedClaim" => key == "CachedControls",
                            _ => true,
                        })
            } else {
                // Preserve the exact stock Core integrations already used by this node.
                !edge.starts_with("Planner@") && native.contains(&edge)
            };
            if !allowed {
                return Err(field_error(
                    location,
                    key,
                    field,
                    &format!("undeclared task reference {edge:?}"),
                ));
            }
        }
    }
    Ok(())
}

fn validate_inheritance(location: &str, nodes: &Nodes) -> Result<()> {
    for key in nodes.keys() {
        let mut visited = BTreeSet::new();
        let mut current = key.as_str();
        while let Some(base) = nodes
            .get(current)
            .and_then(|node| node["baseTask"].as_str())
            .and_then(|base| base.strip_prefix('@'))
        {
            if !visited.insert(current) {
                return Err(field_error(
                    location,
                    key,
                    "baseTask",
                    "cyclic local inheritance",
                ));
            }
            current = base;
        }
    }
    Ok(())
}

fn rect(value: &Value, relative: bool) -> bool {
    let Some(values) = value.as_array().filter(|array| array.len() == 4) else {
        return false;
    };
    let values: Vec<_> = values.iter().filter_map(Value::as_i64).collect();
    let [x, y, w, h] = values.as_slice() else {
        return false;
    };
    if relative {
        return (-1280..1280).contains(x)
            && (-720..720).contains(y)
            && (1..=1280).contains(w)
            && (1..=720).contains(h);
    }
    (0..1280).contains(x)
        && (0..720).contains(y)
        && (1..=1280 - x).contains(w)
        && (1..=720 - y).contains(h)
}

fn strings(value: &Value) -> bool {
    value.as_array().is_some_and(|values| {
        values
            .iter()
            .all(|v| v.as_str().is_some_and(|s| !s.is_empty()))
    })
}

fn validate_templates(location: &str, key: &str, value: &Value) -> Result<()> {
    let valid = |name: &str| {
        !name.contains(['\\', ':', '\0'])
            && name.ends_with(".png")
            && name
                .split('/')
                .all(|part| !part.is_empty() && part != "." && part != "..")
    };
    if value.as_str().is_some_and(valid)
        || (strings(value)
            && value.as_array().is_some_and(|names| {
                !names.is_empty() && names.iter().filter_map(Value::as_str).all(valid)
            }))
    {
        return Ok(());
    }
    Err(field_error(
        location,
        key,
        "template",
        "expected safe PNG filename(s)",
    ))
}

fn validate_fields(location: &str, key: &str, node: &Map<String, Value>) -> Result<()> {
    if node.is_empty() || node.contains_key("baseTask") && node.contains_key("$inherit") {
        return Err(Error::GraphAsset(format!(
            "graph asset {location}: invalid node {key}"
        )));
    }
    for (field, value) in node {
        let valid = match field.as_str() {
            "roi" | "specificRect" => rect(value, false),
            "rectMove" => rect(
                value,
                node.get("action").and_then(Value::as_str) != Some("Swipe"),
            ),
            "template" => {
                validate_templates(location, key, value)?;
                true
            }
            "baseTask" | "$inherit" | "algorithm" | "action" => {
                value.as_str().is_some_and(|s| !s.is_empty())
            }
            "preDelay" | "postDelay" | "maxTimes" => {
                value.as_u64().is_some_and(|n| n <= i32::MAX as u64)
            }
            "text" => strings(value),
            field if EDGE_LISTS.contains(&field) => strings(value),
            _ => true,
        };
        if !valid {
            let reason = if matches!(field.as_str(), "roi" | "specificRect" | "rectMove") {
                "invalid rectangle for the 1280×720 viewport"
            } else {
                "invalid field value"
            };
            return Err(field_error(location, key, field, reason));
        }
    }
    Ok(())
}

/// Load an individual bundled-format asset or a materialized Planner node map for
/// the developer probe. A bundled-format file is identified by its asset filename.
pub fn probe_graph(path: &Path, prefix: &str, values: &Value) -> Result<Nodes> {
    let path = std::path::absolute(path).map_err(|error| Error::GraphAsset(error.to_string()))?;
    let location = path.display().to_string();
    let source = read_limited(&path)?
        .ok_or_else(|| Error::GraphAsset(format!("missing graph asset {location}")))?;
    let raw = parse_nodes(&location, &source)?;
    let name = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    if raw.keys().all(|key| key.starts_with("Planner@")) {
        return materialized_probe(&location, raw);
    }
    if matches!(name, "reward-navigation" | TEMPLATES) {
        return Err(Error::GraphAsset(format!(
            "graph asset {location} is a planning fragment; probe a materialized graph instead"
        )));
    }
    if !GRAPHS.iter().any(|(asset, _)| *asset == name) {
        return Err(Error::GraphAsset(format!("unknown graph asset {location}")));
    }
    if !prefix.strip_prefix("Planner@").is_some_and(identifier) {
        return Err(Error::GraphAsset(
            "probe namespace must have the form Planner@Name".into(),
        ));
    }
    let assets = GraphAssets::load(path.parent())?;
    let mut bindings = sample_bindings(name);
    let options = node_object(&location, "bindings", values)?;
    for (option, value) in options {
        let target = bindings
            .get_mut(option)
            .ok_or_else(|| field_error(&location, "bindings", option, "unknown parameter"))?;
        *target = value.clone();
    }
    let mut nodes = Nodes::new();
    if let Some(shared) = shared_asset(name) {
        nodes.extend(assets.instantiate(shared, prefix, &sample_bindings(shared), &[])?);
    }
    nodes.extend(assets.instantiate(name, prefix, &bindings, &[])?);
    materialized_probe(&location, crate::private_graph::prefix(nodes, prefix))
}

fn identifier(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn materialized_probe(location: &str, nodes: Nodes) -> Result<Nodes> {
    if nodes.is_empty() {
        return Err(Error::GraphAsset(format!(
            "graph asset {location} is empty"
        )));
    }
    for (key, value) in &nodes {
        if !key
            .strip_prefix("Planner@")
            .is_some_and(|key| key.split('@').all(identifier))
        {
            return Err(Error::GraphAsset(format!(
                "graph asset {location}: expected a private Planner@ node, got {key:?}"
            )));
        }
        let node = node_object(location, key, value)?;
        validate_fields(location, key, node)?;
        if node.contains_key("$inherit") {
            return Err(field_error(
                location,
                key,
                "$inherit",
                "unresolved asset inheritance",
            ));
        }
        for field in EDGE_LISTS.iter().copied().chain(["baseTask"]) {
            if let Some(value) = node.get(field) {
                for edge in references(field, value) {
                    if edge.starts_with('@')
                        || edge.starts_with("Planner@") && !nodes.contains_key(edge)
                    {
                        return Err(field_error(
                            location,
                            key,
                            field,
                            &format!("undeclared task reference {edge:?}"),
                        ));
                    }
                }
            }
        }
    }
    Ok(nodes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_every_embedded_asset_and_resolves_probe_entry() {
        let assets = GraphAssets::read(None).unwrap();
        assert_eq!(assets.0.graphs.len(), GRAPHS.len());
        for &(name, _) in GRAPHS {
            if name == "reward-navigation" {
                continue;
            }
            let path = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("graphs")
                .join(format!("{name}.json"));
            probe_graph(&path, "Planner@TestProbe", &json!({})).unwrap();
        }
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("graphs/rewards.json");
        let nodes = probe_graph(
            &path,
            "Planner@Rewards0",
            &json!({"mission_texts":["领取条件"]}),
        )
        .unwrap();
        assert_eq!(
            nodes["Planner@Rewards0@MissionReady"]["text"],
            json!(["领取条件"])
        );
        assert_eq!(
            nodes["Planner@Rewards0@Received"]["specificRect"],
            json!([620, 625, 40, 35])
        );
    }

    #[test]
    fn rejects_invalid_override_even_when_its_graph_is_not_used() {
        let dir = tempfile::tempdir().unwrap();
        let asset = dir.path().join("rewards.json");
        let validate_error = |expected: &str| {
            let error = GraphAssets::load(Some(dir.path())).unwrap_err().to_string();
            assert!(error.contains("rewards.json"), "{error}");
            assert!(error.contains(expected), "{error}");
        };
        fs::write(&asset, "{\n").unwrap();
        validate_error("line 2");
        fs::write(&asset, r#"{"Received":{"next":[],"next":["Fight"]}}"#).unwrap();
        validate_error("duplicate key \"next\"");
        let defaults = parse_nodes("test", include_str!("../graphs/rewards.json")).unwrap();
        let mut nodes = defaults.clone();
        nodes.remove("Received");
        fs::write(&asset, serde_json::to_vec(&nodes).unwrap()).unwrap();
        validate_error("missing required node Received");
        for (field, value, message) in [
            (
                "roi",
                json!([1250, 0, 40, 20]),
                "Received.roi: invalid rectangle",
            ),
            (
                "specificRect",
                json!([620, 720, 40, 35]),
                "Received.specificRect: invalid rectangle",
            ),
            (
                "next",
                json!(["@Typo"]),
                "undeclared task reference \"@Typo\"",
            ),
            (
                "sub",
                json!(["Planner@Other@Received"]),
                "undeclared task reference",
            ),
            ("baseTask", json!("@Received"), "cyclic local inheritance"),
            (
                "next",
                json!(["Fight"]),
                "undeclared task reference \"Fight\"",
            ),
        ] {
            let mut nodes = defaults.clone();
            nodes.get_mut("Received").unwrap()[field] = value;
            fs::write(&asset, serde_json::to_vec(&nodes).unwrap()).unwrap();
            validate_error(message);
        }
    }

    #[test]
    fn task_template_mapping_overrides_stock_binding() {
        let dir = tempfile::tempdir().unwrap();
        let mut templates =
            parse_map("test", include_str!("../graphs/task-templates.json")).unwrap();
        templates.insert("Return".into(), json!("CustomBack.png"));
        fs::write(
            dir.path().join("task-templates.json"),
            serde_json::to_vec(&templates).unwrap(),
        )
        .unwrap();
        let assets = GraphAssets::load(Some(dir.path())).unwrap();
        assert_eq!(
            assets.with(|| crate::private_graph::home("Planner@Test"))["Back"]["template"],
            "CustomBack.png"
        );
    }
}
