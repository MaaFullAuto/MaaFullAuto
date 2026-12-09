//! Strict configuration snapshots. Parsing never starts or enables an account implicitly.
pub mod credentials;
pub mod workspace;
use crate::{Error, Result};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Write,
    path::{Path, PathBuf},
};
use unicode_casefold::UnicodeCaseFold;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    pub profiles: Vec<Profile>,
    #[serde(default)]
    pub queues: Vec<Queue>,
    #[serde(default)]
    pub mumu: Mumu,
    #[serde(default)]
    pub maa_core: MaaCore,
    #[serde(default)]
    pub skland: Skland,
    #[serde(default)]
    pub schedules: Vec<Schedule>,
    #[serde(default)]
    pub game_update: GameUpdate,
    #[serde(default)]
    pub cleanup: Cleanup,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Queue {
    pub route: workspace::planning::Route,
    pub id: String,
    pub members: Vec<QueueMember>,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub times: Vec<String>,
    #[serde(default = "weekdays")]
    pub weekdays: Vec<u8>,
}
impl Queue {
    pub fn template_id(&self) -> Option<&str> {
        self.route.queue.as_deref()
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueueMember {
    pub profile: String,
    pub schedule: String,
}
/// Account fields frozen in daily history. Public TOML is checked by `workspace::Account`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Profile {
    pub name: String,
    #[serde(default)]
    pub emulator_name: Option<String>,
    /// Other configured accounts on the device selected for this occurrence.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub emulator_peers: Vec<String>,
    #[serde(default)]
    pub character_name: Option<String>,
    #[serde(default)]
    pub enabled: bool,
}
impl Profile {
    pub fn emulator_name(&self) -> &str {
        self.emulator_name.as_deref().unwrap_or(&self.name)
    }
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Mumu {
    pub path: Option<PathBuf>,
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CoreMode {
    Official,
    #[default]
    Patched,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct MaaCore {
    pub directory: PathBuf,
    #[serde(default)]
    pub core_mode: CoreMode,
    pub resource_dir: Option<PathBuf>,
    pub adb_path: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub graph_overrides: Option<PathBuf>,
    pub touch_mode: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ocr: Option<Ocr>,
}
impl Default for MaaCore {
    fn default() -> Self {
        Self {
            directory: "data/runtimes".into(),
            core_mode: CoreMode::Patched,
            resource_dir: None,
            adb_path: None,
            graph_overrides: None,
            touch_mode: "MiniTouch".into(),
            ocr: None,
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Skland {
    pub auth_dir: PathBuf,
}
impl Default for Skland {
    fn default() -> Self {
        Self {
            auth_dir: "auth".into(),
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct GameUpdate {
    pub enabled: bool,
    pub time: String,
    pub poll_interval: u32,
    pub resource_timeout: u32,
}
impl Default for GameUpdate {
    fn default() -> Self {
        Self {
            enabled: false,
            time: "11:00".into(),
            poll_interval: 30,
            resource_timeout: 3600,
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Cleanup {
    pub enabled: bool,
    pub apk_days: u32,
    pub download_days: u32,
    pub cache_days: u32,
    pub core_keep: u32,
    pub log_days: u32,
    pub history_days: u32,
    pub diagnostics_days: u32,
}
impl Default for Cleanup {
    fn default() -> Self {
        Self {
            enabled: true,
            apk_days: 1,
            download_days: 3,
            cache_days: 3,
            core_keep: 1,
            log_days: 7,
            history_days: 14,
            diagnostics_days: 7,
        }
    }
}
/// Native MaaCore parameters inherit by task type and parameter name.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct CoreParameters(BTreeMap<String, serde_json::Map<String, serde_json::Value>>);

impl CoreParameters {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn for_task(&self, name: &str) -> Option<&serde_json::Map<String, serde_json::Value>> {
        self.0.get(name)
    }

    pub fn get(&self, task: &str, field: &str) -> Option<&serde_json::Value> {
        self.for_task(task)?.get(field)
    }

    fn with_overrides(&self, layer: &Self) -> Self {
        let mut merged = self.clone();
        for (name, fields) in &layer.0 {
            merged
                .0
                .entry(name.clone())
                .or_default()
                .extend(fields.clone());
        }
        merged
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Schedule {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timetable: Option<workspace::planning::TimetableBinding>,
    pub id: String,
    pub profiles: Vec<String>,
    pub times: Vec<String>,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "weekdays")]
    pub weekdays: Vec<u8>,
    #[serde(default = "timeout")]
    pub execution_timeout: u32,
    #[serde(default)]
    pub client_type: Option<String>,
    pub session: Session,
    #[serde(default)]
    pub tasks: Vec<Task>,
    #[serde(default)]
    pub options: CoreOptions,
    #[serde(default, skip_serializing_if = "CoreParameters::is_empty")]
    pub core: CoreParameters,
    pub sidestory: workspace::Sidestory,
    #[serde(default)]
    pub inventory: InventoryConfig,
    #[serde(default)]
    pub infrast_inventory: Option<workspace::InfrastInventory>,
}
impl Schedule {
    pub fn emulator(&self) -> Option<&str> {
        self.timetable.as_ref().map(|t| t.emulator.as_str())
    }
}
fn weekdays() -> Vec<u8> {
    (1..=7).collect()
}
fn timeout() -> u32 {
    7200
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Session {
    pub startup: Option<BTreeMap<String, serde_json::Value>>,
    pub closedown: Option<BTreeMap<String, serde_json::Value>>,
}
impl Session {
    fn for_client(client: &str) -> Self {
        let closedown = BTreeMap::from([("client_type".into(), serde_json::json!(client))]);
        Self {
            startup: Some(closedown.clone()),
            closedown: Some(closedown),
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Task {
    #[serde(rename = "type")]
    pub task_type: String,
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default)]
    pub params: BTreeMap<String, serde_json::Value>,
    #[serde(default)]
    pub strategy: Strategy,
    #[serde(default)]
    pub file: Option<PathBuf>,
    #[serde(default)]
    pub files: BTreeMap<String, PathBuf>,
    #[serde(default)]
    pub plan_index: Option<PlanIndex>,
    #[serde(default)]
    pub priority: Option<Vec<FightPriority>>,
    #[serde(default)]
    pub material_stages: Option<OrderedStringMap>,
    #[serde(default)]
    pub fallback_stages: Option<Vec<String>>,
    #[serde(default)]
    pub processing: Option<Processing>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sss_tool_men: Option<BTreeMap<String, Vec<workspace::SssCandidate>>>,
}
/// User order breaks equal-stock ties among deficient chips. A sorted map would silently change
/// the selected chip stage even though all target values remained identical.
#[derive(Debug, Clone, Default)]
pub struct OrderedTargets(pub Vec<(String, u64)>);
impl OrderedTargets {
    pub fn iter(&self) -> impl Iterator<Item = &(String, u64)> {
        self.0.iter()
    }
}
impl Serialize for OrderedTargets {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = s.serialize_map(Some(self.0.len()))?;
        for (k, v) in &self.0 {
            map.serialize_entry(k, v)?;
        }
        map.end()
    }
}
impl<'de> Deserialize<'de> for OrderedTargets {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = OrderedTargets;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("ordered chip target map")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut pairs = Vec::new();
                let mut seen = BTreeSet::new();
                while let Some((k, v)) = map.next_entry::<String, u64>()? {
                    if !seen.insert(k.clone()) {
                        return Err(serde::de::Error::custom("duplicate chip target"));
                    }
                    pairs.push((k, v));
                }
                Ok(OrderedTargets(pairs))
            }
        }
        d.deserialize_map(Visitor)
    }
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Strategy {
    #[default]
    Fixed,
    Expert,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum PlanIndex {
    Index(u32),
    Auto(String),
}
/// The persistent selection names a Windows device. Its LUID is resolved by each worker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "backend", rename_all = "snake_case", deny_unknown_fields)]
pub enum Ocr {
    Auto {},
    Cpu {},
    Gpu(GpuAdapter),
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GpuAdapter {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub instance_path: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub description: String,
}

impl GpuAdapter {
    pub fn validate(&self) -> std::result::Result<(), &'static str> {
        if self.instance_path.is_empty() && self.description.is_empty() {
            return Err("GPU OCR requires instance_path or description");
        }
        for value in [&self.instance_path, &self.description] {
            if value.trim() != value || value.chars().any(char::is_control) {
                return Err("invalid GPU OCR instance_path or description");
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CoreOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ocr: Option<Ocr>,
    pub instance_options: BTreeMap<String, serde_json::Value>,
}
pub const NINE_COLORED_DEER: &str = "九色鹿";

/// Parse a processing strategy operator key (`"干员名"`, `"干员名:精一"`, or `"干员名:精二"`).
pub fn parse_processing_operator(raw: &str) -> Option<(&str, Option<u64>)> {
    let (name, min_elite) = match raw.split_once(':') {
        None => (raw, None),
        Some((name, "精一")) => (name, Some(1)),
        Some((name, "精二")) => (name, Some(2)),
        Some(_) => return None,
    };
    if name.is_empty()
        || name.trim() != name
        || name.contains(':')
        || name.chars().any(char::is_control)
    {
        return None;
    }
    Some((name, min_elite))
}

/// Non-negative inventory target or positive infinity ("never consume").
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum StockTarget {
    Count(u64),
    Infinity,
}

impl Default for StockTarget {
    fn default() -> Self {
        Self::Count(0)
    }
}

impl StockTarget {
    pub fn as_finite(self) -> Option<u64> {
        match self {
            Self::Count(n) => Some(n),
            Self::Infinity => None,
        }
    }

    pub fn is_zero(self) -> bool {
        self == Self::Count(0)
    }

    pub fn is_infinite(self) -> bool {
        self == Self::Infinity
    }
}

impl Serialize for StockTarget {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        match *self {
            Self::Count(n) => serializer.serialize_u64(n),
            Self::Infinity => serializer.serialize_str("+inf"),
        }
    }
}

impl<'de> Deserialize<'de> for StockTarget {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = StockTarget;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a non-negative integer or +inf")
            }
            fn visit_u64<E: serde::de::Error>(self, v: u64) -> std::result::Result<Self::Value, E> {
                Ok(StockTarget::Count(v))
            }
            fn visit_i64<E: serde::de::Error>(self, v: i64) -> std::result::Result<Self::Value, E> {
                u64::try_from(v)
                    .map(StockTarget::Count)
                    .map_err(|_| E::custom("inventory target cannot be negative"))
            }
            fn visit_f64<E: serde::de::Error>(self, v: f64) -> std::result::Result<Self::Value, E> {
                if v.is_infinite() && v.is_sign_positive() {
                    Ok(StockTarget::Infinity)
                } else {
                    Err(E::custom(
                        "inventory target must be a non-negative integer or +inf",
                    ))
                }
            }
            fn visit_str<E: serde::de::Error>(
                self,
                v: &str,
            ) -> std::result::Result<Self::Value, E> {
                let s = v.trim();
                if s.eq_ignore_ascii_case("inf") || s.eq_ignore_ascii_case("+inf") || s == "∞" {
                    Ok(StockTarget::Infinity)
                } else {
                    Err(E::custom(format!("invalid inventory target: {v}")))
                }
            }
        }
        deserializer.deserialize_any(Visitor)
    }
}

/// Convert a TOML value into JSON, mapping positive float infinity (`+inf` / `inf`)
/// into `"+inf"` instead of letting `serde_json` turn it into `null`.
pub fn toml_value_to_json(value: &toml::Value) -> Result<serde_json::Value> {
    match value {
        toml::Value::String(s) => Ok(serde_json::Value::String(s.clone())),
        toml::Value::Integer(n) => Ok(serde_json::Value::Number((*n).into())),
        toml::Value::Float(f) => {
            if f.is_infinite() && f.is_sign_positive() {
                Ok(serde_json::Value::String("+inf".into()))
            } else if f.is_finite() {
                serde_json::Number::from_f64(*f)
                    .map(serde_json::Value::Number)
                    .ok_or_else(|| invalid("invalid floating point number in configuration"))
            } else {
                Err(invalid("unsupported non-finite number in configuration"))
            }
        }
        toml::Value::Boolean(b) => Ok(serde_json::Value::Bool(*b)),
        toml::Value::Datetime(dt) => Ok(serde_json::Value::String(dt.to_string())),
        toml::Value::Array(items) => items
            .iter()
            .map(toml_value_to_json)
            .collect::<Result<Vec<_>>>()
            .map(serde_json::Value::Array),
        toml::Value::Table(table) => toml_table_to_json(table),
    }
}

pub fn toml_table_to_json(table: &toml::Table) -> Result<serde_json::Value> {
    let mut out = serde_json::Map::with_capacity(table.len());
    for (k, v) in table {
        out.insert(k.clone(), toml_value_to_json(v)?);
    }
    Ok(serde_json::Value::Object(out))
}

/// Canonical non-activity farming priority categories.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FightPriority {
    Chips,
    PurchaseCertificates,
    Materials,
    Lmd,
    SkillSummaries,
}

/// Unified stock-keeping targets shared by farming, SideStory, and workshop processing.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct InventoryConfig {
    pub chips: OrderedTargets,
    pub purchase_certificates: u64,
    pub lmd: u64,
    pub skill_summaries: [u64; 3],
    pub carbons: [u64; 3],
    pub materials: BTreeMap<String, StockTarget>,
}

impl InventoryConfig {
    pub fn material_target(
        &self,
        item_id: &str,
        name: Option<&str>,
        tier: Option<&str>,
    ) -> StockTarget {
        if let Some(&target) = self.materials.get(item_id) {
            return target;
        }
        if let Some(name) = name
            && let Some(&target) = self.materials.get(name)
        {
            return target;
        }
        if let Some(tier) = tier
            && let Some(&target) = self.materials.get(tier)
        {
            return target;
        }
        StockTarget::Count(0)
    }

    pub fn validate(&self) -> Result<()> {
        if self.chips.iter().any(|(k, _)| {
            !CHIP_ITEM_IDS.contains(&k.as_str())
                && (k.trim().is_empty()
                    || k.trim() != k
                    || k.bytes().all(|b| b.is_ascii_digit())
                    || k.chars().any(char::is_control))
        }) {
            return Err(invalid("chip target must be a directly dropped chip"));
        }
        if self
            .materials
            .keys()
            .any(|k| k.trim().is_empty() || k.trim() != k || k.chars().any(char::is_control))
        {
            return Err(invalid("invalid inventory material key"));
        }
        Ok(())
    }
}

/// Map preserving key insertion order through TOML and JSON round-trips.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OrderedStringMap(pub Vec<(String, String)>);

impl OrderedStringMap {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.0.iter().map(|(k, v)| (k.as_str(), v.as_str()))
    }
}

impl Serialize for OrderedStringMap {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(Some(self.0.len()))?;
        for (k, v) in &self.0 {
            map.serialize_entry(k, v)?;
        }
        map.end()
    }
}

impl<'de> Deserialize<'de> for OrderedStringMap {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        struct OrderedVisitor;
        impl<'de> serde::de::Visitor<'de> for OrderedVisitor {
            type Value = OrderedStringMap;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("an ordered map of material names to stage codes")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut access: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut entries = Vec::new();
                let mut seen = BTreeSet::new();
                while let Some((key, value)) = access.next_entry::<String, String>()? {
                    if !seen.insert(key.clone()) {
                        return Err(serde::de::Error::custom(format!(
                            "duplicate material stage mapping {key}"
                        )));
                    }
                    entries.push((key, value));
                }
                Ok(OrderedStringMap(entries))
            }
        }
        deserializer.deserialize_map(OrderedVisitor)
    }
}

/// Map preserving key insertion order through TOML and JSON round-trips.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OrderedStringListMap(pub Vec<(String, Vec<String>)>);

impl OrderedStringListMap {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &[String])> {
        self.0.iter().map(|(k, v)| (k.as_str(), v.as_slice()))
    }

    pub fn contains_key(&self, key: &str) -> bool {
        self.0.iter().any(|(k, _)| k == key)
    }
}

impl Serialize for OrderedStringListMap {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(Some(self.0.len()))?;
        for (k, v) in &self.0 {
            map.serialize_entry(k, v)?;
        }
        map.end()
    }
}

impl<'de> Deserialize<'de> for OrderedStringListMap {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        struct OrderedVisitor;
        impl<'de> serde::de::Visitor<'de> for OrderedVisitor {
            type Value = OrderedStringListMap;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a map of operator names to allowed material filter lists")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut access: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut entries = Vec::new();
                let mut seen = BTreeSet::new();
                while let Some((key, value)) = access.next_entry::<String, Vec<String>>()? {
                    if !seen.insert(key.clone()) {
                        return Err(serde::de::Error::custom(format!(
                            "duplicate processing operator {key}"
                        )));
                    }
                    entries.push((key, value));
                }
                Ok(OrderedStringListMap(entries))
            }
        }
        deserializer.deserialize_map(OrderedVisitor)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct NineColoredDeer {
    pub padding_materials: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Processing {
    pub strategy: OrderedStringListMap,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nine_colored_deer: Option<NineColoredDeer>,
}

impl Processing {
    pub fn has_nine_colored_deer(&self) -> bool {
        self.nine_colored_deer
            .as_ref()
            .is_some_and(|deer| !deer.padding_materials.is_empty())
    }

    pub fn is_active(&self) -> bool {
        !self.strategy.is_empty() || self.has_nine_colored_deer()
    }
}
pub const CHIP_ITEM_IDS: [&str; 16] = [
    "3261", "3231", "3262", "3232", "3251", "3241", "3252", "3242", "3211", "3271", "3212", "3272",
    "3221", "3281", "3222", "3282",
];
pub fn is_annihilation_stage(stage: Option<&str>) -> bool {
    stage.is_some_and(|s| s == "Annihilation" || s.ends_with("@Annihilation"))
}
/// Delegation uses a guarded Custom graph which never replenishes sanity.
pub fn delegation_consumables_disabled(params: &BTreeMap<String, serde_json::Value>) -> bool {
    [
        "medicine",
        "stone",
        "expiring_medicine",
        "medicine_expire_days",
    ]
    .iter()
    .all(|key| {
        params.get(*key).is_none_or(|value| {
            value.as_i64() == Some(0) || value == &serde_json::Value::Bool(false)
        })
    })
}
/// Template names exported into Planner's private MaaCore resource directory.
pub fn valid_image_name(name: &str) -> bool {
    name.strip_prefix("custom-maa-planner/custom-maa-planner-")
        .and_then(|s| s.strip_suffix(".png"))
        .is_some_and(|s| {
            !s.is_empty()
                && s.len() <= 120
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'@' | b'-'))
        })
}
fn validate_fallback_stages(stages: &[String]) -> Result<()> {
    if stages.is_empty()
        || !unique(stages)
        || stages.iter().any(|stage| !valid_fallback_stage(stage))
    {
        return Err(invalid("invalid or duplicate fallback stages"));
    }
    Ok(())
}

pub fn valid_fallback_stage(stage: &str) -> bool {
    if let Some(rest) = stage.strip_prefix("PR-") {
        return matches!(
            rest,
            "A-1" | "A-2" | "B-1" | "B-2" | "C-1" | "C-2" | "D-1" | "D-2"
        );
    }
    let Some((zone, level)) = stage.split_once('-') else {
        return false;
    };
    if level.starts_with('0') || !level.bytes().all(|c| c.is_ascii_digit()) {
        return false;
    }
    let Ok(level) = level.parse::<u32>() else {
        return false;
    };
    if level == 0 {
        return false;
    }
    match zone {
        "AP" | "CA" | "SK" => level <= 5,
        "CE" | "LS" => level <= 6,
        _ => {
            let zone = zone
                .strip_prefix("JT")
                .or_else(|| zone.strip_prefix('S'))
                .or_else(|| zone.strip_prefix('R'))
                .or_else(|| zone.strip_prefix('M'))
                .unwrap_or(zone);
            !zone.is_empty() && zone.bytes().all(|c| c.is_ascii_digit())
        }
    }
}
pub fn valid_profile_name(name: &str) -> bool {
    nonempty(name) && name != "admin" && safe_filename_stem(name)
}
fn safe_filename_stem(name: &str) -> bool {
    if name.is_empty()
        || name.encode_utf16().count() + 5 > 255
        || name.ends_with(['.', ' '])
        || name
            .chars()
            .any(|c| c.is_control() || "<>:\"/\\|?*".contains(c))
    {
        return false;
    }
    let base = name
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end_matches(' ')
        .to_uppercase();
    if matches!(
        base.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return false;
    }
    if let Some(suffix) = base
        .strip_prefix("COM")
        .or_else(|| base.strip_prefix("LPT"))
        && matches!(
            suffix,
            "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
        )
    {
        return false;
    }
    true
}
fn yes() -> bool {
    true
}
#[derive(Debug, Clone)]
pub struct Snapshot {
    pub config: Config,
    pub revision: String,
    pub content: String,
}
pub fn revision(content: &[u8]) -> String {
    hex::encode(Sha256::digest(content))
}
fn invalid(message: impl Into<String>) -> Error {
    Error::Invalid(message.into())
}
fn nonempty(value: &str) -> bool {
    !value.trim().is_empty()
}
fn unique<T: Ord>(values: &[T]) -> bool {
    values.iter().collect::<BTreeSet<_>>().len() == values.len()
}
pub fn parse_time(value: &str) -> Result<chrono::NaiveTime> {
    if value.len() != 5
        || value.as_bytes()[2] != b':'
        || !value
            .bytes()
            .enumerate()
            .all(|(i, c)| i == 2 || c.is_ascii_digit())
    {
        return Err(invalid("time must be HH:MM"));
    }
    chrono::NaiveTime::parse_from_str(value, "%H:%M").map_err(|_| invalid("invalid clock time"))
}
fn days(values: &[u8]) -> bool {
    !values.is_empty() && unique(values) && values.iter().all(|v| (1..=7).contains(v))
}
impl Config {
    pub fn devices_for<'a>(&'a self, profile: &'a Profile) -> impl Iterator<Item = &'a str> {
        std::iter::once(profile.emulator_name()).chain(self.queues.iter().filter_map(move |q| {
            q.members
                .iter()
                .any(|m| m.profile == profile.name)
                .then_some(q.route.emulator.as_str())
        }))
    }
    pub fn uses_emulator(&self, profile: &Profile, emulator: &str) -> bool {
        self.devices_for(profile)
            .any(|name| name.case_fold().eq(emulator.case_fold()))
    }
    pub fn emulator_accounts<'a>(&'a self, emulator: &'a str) -> impl Iterator<Item = &'a Profile> {
        self.profiles
            .iter()
            .filter(move |p| self.uses_emulator(p, emulator))
    }
    pub fn shared_emulator(&self, emulator: &str) -> bool {
        self.emulator_accounts(emulator).nth(1).is_some()
    }
    pub fn validate(&self) -> Result<()> {
        let names: BTreeSet<_> = self.profiles.iter().map(|p| &p.name).collect();
        if names.len() != self.profiles.len() {
            return Err(invalid("duplicate profile name"));
        }
        for p in &self.profiles {
            if !valid_profile_name(&p.name)
                || [&p.emulator_name, &p.character_name]
                    .iter()
                    .any(|v| v.as_ref().is_some_and(|s| !nonempty(s)))
            {
                return Err(invalid("invalid profile name or optional name"));
            }
        }
        let mut queue_ids = BTreeSet::new();
        for queue in &self.queues {
            if !safe_filename_stem(&queue.id)
                || !queue_ids.insert(&queue.id)
                || (queue.enabled && queue.times.is_empty())
                || !days(&queue.weekdays)
                || !unique(&queue.times)
            {
                return Err(invalid("invalid queue identifier, members or timer"));
            }
            for time in &queue.times {
                parse_time(time)?;
            }
            let mut members = BTreeSet::new();
            for member in &queue.members {
                let schedule = workspace::schedule_id(&member.profile, &member.schedule);
                if !members.insert((&member.profile, &member.schedule))
                    || !self
                        .schedules
                        .iter()
                        .any(|s| s.id == schedule && s.profiles.contains(&member.profile))
                {
                    return Err(invalid(
                        "queue members require unique, existing account schemes",
                    ));
                }
            }
            let route = &queue.route;
            if !nonempty(&route.emulator)
                || !(1..=2).contains(&route.rounds)
                || route.queue.is_none()
                    && (route.rounds != 1
                        || queue
                            .members
                            .windows(2)
                            .any(|w| w[0].profile != w[1].profile))
            {
                return Err(invalid("invalid timetable routing"));
            }
        }
        if !nonempty(&self.maa_core.touch_mode) {
            return Err(invalid("touch_mode cannot be empty"));
        }
        parse_time(&self.game_update.time)?;
        if ![10, 30, 60].contains(&self.game_update.poll_interval)
            || self.game_update.resource_timeout == 0
            || self.cleanup.core_keep == 0
            || self.cleanup.log_days == 0
            || self.cleanup.history_days == 0
        {
            return Err(invalid("invalid maintenance limits"));
        }
        let mut ids = BTreeSet::new();
        for s in &self.schedules {
            if !safe_filename_stem(&s.id) || s.id.chars().count() > 80 || !ids.insert(&s.id) {
                return Err(invalid("invalid or duplicate schedule id"));
            }
            if s.tasks.is_empty()
                || s.timetable.as_ref().is_some_and(|t| {
                    !safe_filename_stem(&t.id) || !nonempty(&t.emulator) || !nonempty(&t.scheme)
                })
                || s.timetable.is_none() && (s.enabled || !s.times.is_empty())
                || s.profiles.is_empty()
                || !unique(&s.profiles)
                || s.profiles.iter().any(|p| !names.contains(p))
                || (s.enabled && s.times.is_empty())
                || !unique(&s.times)
                || !days(&s.weekdays)
                || s.execution_timeout == 0
            {
                return Err(invalid("invalid schedule references, times or limits"));
            }
            for t in &s.times {
                parse_time(t)?;
            }
            if s.options
                .instance_options
                .get("kill_adb_on_exit")
                .is_some_and(|v| v != &serde_json::Value::Bool(false))
            {
                return Err(invalid("kill_adb_on_exit is prohibited"));
            }
            if !unique(&s.sidestory.shop_blacklist)
                || s.sidestory.shop_blacklist.iter().any(|v| !nonempty(v))
            {
                return Err(invalid("invalid sidestory policy"));
            }
            s.inventory.validate()?;
            if let Some(inventory) = &s.infrast_inventory {
                inventory.validate()?;
            } else if s
                .tasks
                .iter()
                .any(|t| t.task_type == "Infrast" && t.strategy == Strategy::Expert)
            {
                return Err(invalid("expert Infrast requires inventory policy"));
            }
            let mut annihilation_count = 0;
            for t in &s.tasks {
                t.validate()?;
                if t.strategy == Strategy::Expert && t.annihilation() {
                    annihilation_count += 1;
                }
            }
            if annihilation_count > 1 {
                return Err(invalid("at most one annihilation expert task is permitted"));
            }
            if s.client_type.as_deref().is_some_and(|c| c != "Official") {
                return Err(invalid("only the Official client is supported"));
            }
        }
        Ok(())
    }
    fn resolve_paths(&mut self, base: &Path) -> Result<()> {
        fn resolve(p: &mut PathBuf, base: &Path) -> Result<()> {
            if p.as_os_str().is_empty() {
                return Err(invalid("path cannot be empty"));
            }
            if let Some(s) = p.to_str()
                && (s == "~" || s.starts_with("~/") || s.starts_with("~\\"))
            {
                let home = std::env::var_os("USERPROFILE")
                    .or_else(|| std::env::var_os("HOME"))
                    .ok_or_else(|| invalid("home directory unavailable"))?;
                *p = PathBuf::from(home).join(s.get(2..).unwrap_or(""));
            }
            if !p.is_absolute() {
                *p = base.join(&*p);
            }
            Ok(())
        }
        if self
            .maa_core
            .graph_overrides
            .as_ref()
            .is_some_and(|path| !path.is_absolute())
        {
            return Err(invalid(
                "advanced.graph_overrides must be an absolute directory path",
            ));
        }
        resolve(&mut self.maa_core.directory, base)?;
        resolve(&mut self.skland.auth_dir, base)?;
        for p in [
            &mut self.mumu.path,
            &mut self.maa_core.resource_dir,
            &mut self.maa_core.adb_path,
        ]
        .into_iter()
        .flatten()
        {
            resolve(p, base)?;
        }
        for task in self.schedules.iter_mut().flat_map(|s| &mut s.tasks) {
            if let Some(path) = &mut task.file {
                resolve(path, base)?;
            }
            for path in task.files.values_mut() {
                resolve(path, base)?;
            }
        }
        Ok(())
    }
}
impl Task {
    fn new<const N: usize>(task_type: &str, fields: [(&str, serde_json::Value); N]) -> Self {
        Self {
            task_type: task_type.into(),
            enabled: true,
            params: fields
                .into_iter()
                .map(|(key, value)| (key.into(), value))
                .collect(),
            strategy: Strategy::Fixed,
            file: None,
            files: BTreeMap::new(),
            plan_index: None,
            priority: None,
            material_stages: None,
            fallback_stages: None,
            processing: None,
            sss_tool_men: None,
        }
    }

    pub fn annihilation(&self) -> bool {
        self.task_type == "Fight"
            && is_annihilation_stage(self.params.get("stage").and_then(serde_json::Value::as_str))
    }

    pub fn ordinary_fight(&self) -> bool {
        self.task_type == "Fight" && !self.annihilation()
    }

    pub fn ordinary_expert(&self) -> bool {
        self.strategy == Strategy::Expert && self.ordinary_fight()
    }
    pub fn sss_formation(&self) -> Option<&BTreeMap<String, Vec<workspace::SssCandidate>>> {
        self.sss_tool_men
            .as_ref()
            .filter(|candidates| !candidates.is_empty())
    }

    fn validate(&self) -> Result<()> {
        const TYPES: [&str; 17] = [
            "Fight",
            "Recruit",
            "Infrast",
            "Mall",
            "Award",
            "Roguelike",
            "Copilot",
            "SSSCopilot",
            "StrongholdProtocol",
            "Clearance",
            "ParadoxCopilot",
            "OperBox",
            "Reclamation",
            "Custom",
            "SingleStep",
            "VideoRecognition",
            "SwitchTheme",
        ];
        if !TYPES.contains(&self.task_type.as_str()) {
            return Err(invalid("invalid daily task type"));
        }
        if self.sss_tool_men.is_some() && self.task_type != "SSSCopilot" {
            return Err(invalid("sss_tool_men requires SSSCopilot"));
        }
        if self.strategy == Strategy::Expert
            && !matches!(self.task_type.as_str(), "Fight" | "Infrast" | "SSSCopilot")
        {
            return Err(invalid(
                "expert strategy requires Fight, Infrast, or SSSCopilot",
            ));
        }
        if self.params.contains_key("filename") {
            return Err(invalid("filename must be frozen through task file"));
        }
        if self.annihilation() && !delegation_consumables_disabled(&self.params) {
            return Err(invalid(
                "annihilation delegation cannot consume medicine or premium currency; leave consumable options unset or zero",
            ));
        }
        if self.strategy == Strategy::Expert
            && self.task_type == "Fight"
            && (self.file.is_some()
                || self
                    .params
                    .get("stage")
                    .is_some_and(|v| v.as_str().is_none_or(|s| s.is_empty())))
        {
            return Err(invalid("Fight expert stage/file is invalid"));
        }
        if self.strategy == Strategy::Expert && self.task_type == "Infrast" {
            if self.file.is_some()
                || self
                    .files
                    .keys()
                    .map(String::as_str)
                    .collect::<BTreeSet<_>>()
                    != BTreeSet::from(["normal", "three_gold", "orundum", "sell_only"])
            {
                return Err(invalid(
                    "Infrast expert requires all four files and no file",
                ));
            }
        } else if !self.files.is_empty() {
            return Err(invalid("files requires Infrast expert"));
        }
        if self.plan_index.is_some() && self.task_type != "Infrast"
            || matches!(&self.plan_index,Some(PlanIndex::Auto(s)) if s!="auto")
        {
            return Err(invalid(
                "plan_index must be a nonnegative index or auto for Infrast",
            ));
        }
        if (self.file.is_some() || !self.files.is_empty()) && self.params.contains_key("plan_index")
        {
            return Err(invalid("plan_index belongs in task fields"));
        }
        if (self.priority.is_some()
            || self.material_stages.is_some()
            || self.fallback_stages.is_some())
            && !self.ordinary_expert()
        {
            return Err(invalid(
                "priority/material_stages/fallback policy requires ordinary Fight expert",
            ));
        }
        if self.ordinary_expert()
            && (self.priority.is_none()
                || self.material_stages.is_none()
                || self.fallback_stages.is_none())
        {
            return Err(invalid(
                "expert Fight requires priority, material_stages and fallback policies",
            ));
        }
        if let Some(priority) = &self.priority
            && !unique(priority)
        {
            return Err(invalid("duplicate fight priority entry"));
        }
        if let Some(stages) = &self.material_stages {
            for (item, stage) in stages.iter() {
                if item.trim().is_empty()
                    || item.trim() != item
                    || item.chars().any(char::is_control)
                    || !valid_fallback_stage(stage)
                {
                    return Err(invalid("invalid fight material stage mapping"));
                }
            }
        }
        if let Some(stages) = &self.fallback_stages {
            validate_fallback_stages(stages)?;
        }
        if let Some(p) = &self.processing {
            let mut seen_operators = BTreeSet::new();
            for (raw_op, tokens) in p.strategy.iter() {
                let Some((name, _)) = parse_processing_operator(raw_op) else {
                    return Err(invalid("invalid explicit processing policy"));
                };
                if name == NINE_COLORED_DEER {
                    return Err(invalid(
                        "九色鹿不能配置在 infrast.processing.strategy 中，请改用 infrast.processing.nine_colored_deer",
                    ));
                }
                if !seen_operators.insert(name)
                    || tokens
                        .iter()
                        .any(|s| s.is_empty() || s.trim() != s || s == "-")
                {
                    return Err(invalid("invalid explicit processing policy"));
                }
            }
            if self.task_type != "Infrast"
                || p.nine_colored_deer.as_ref().is_some_and(|deer| {
                    !unique(&deer.padding_materials)
                        || deer.padding_materials.iter().any(|k| {
                            k.is_empty() || k.trim() != k || k.chars().any(char::is_control)
                        })
                })
            {
                return Err(invalid("invalid explicit processing policy"));
            }
        }
        Ok(())
    }
}
impl Snapshot {
    /// Read an encoded workspace snapshot captured by the daemon.
    pub fn parse(content: &str, path: &Path) -> Result<Self> {
        let documents = workspace::Documents::decode(content)?;
        Self::from_documents(&documents, path)
    }
    pub fn from_documents(documents: &workspace::Documents, path: &Path) -> Result<Self> {
        let content = documents.encode()?;
        let mut config = documents.compile(path)?;
        let path = std::path::absolute(path)?;
        config.resolve_paths(
            path.parent()
                .ok_or_else(|| invalid("config has no parent"))?,
        )?;
        Ok(Self {
            config,
            revision: revision(content.as_bytes()),
            content,
        })
    }
    pub fn load(path: &Path) -> Result<Self> {
        Self::parse(&read_source(path)?, path)
    }
}
/// Serialize cooperating writers with a sidecar lock; compare workspace revisions before replacement.
/// External editors are observed on the next load; they do not participate in this lock.
pub fn replace(
    path: &Path,
    daemon: &str,
    profiles: Option<BTreeMap<String, String>>,
    expected_revision: Option<&str>,
) -> Result<Snapshot> {
    let path = std::path::absolute(path)?;
    let parent = path
        .parent()
        .ok_or_else(|| invalid("config has no parent"))?;
    fs::create_dir_all(parent)?;
    let lock = configuration_lock(&path)?;
    lock.lock_exclusive()?;
    workspace::recover(&path)?;
    let documents = workspace::Documents::for_files(&path, daemon, profiles)?;
    let snapshot = Snapshot::from_documents(&documents, &path)?;
    if let Some(expected) = expected_revision {
        let observed = match workspace::read(&path) {
            Ok(files) => Some(revision(files.encode()?.as_bytes())),
            Err(Error::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        if observed.as_deref() != Some(expected) {
            return Err(Error::Conflict("configuration revision changed".into()));
        }
    }
    workspace::publish(&path, &documents)?;
    Ok(snapshot)
}

/// Publish the workspace frozen by a validated edit, under the same file lock as direct file updates.
pub fn publish_source(
    path: &Path,
    source: &str,
    expected_revision: Option<&str>,
) -> Result<Snapshot> {
    let documents = workspace::Documents::decode(source)?;
    replace(
        path,
        &documents.daemon,
        Some(documents.accounts),
        expected_revision,
    )
}

/// Create a complete default configuration without overwriting an existing file.
pub fn create_default(path: &Path, content: &str) -> Result<()> {
    Snapshot::from_documents(
        &workspace::Documents::for_files(path, content, Some(BTreeMap::new()))?,
        path,
    )?;
    let parent = path
        .parent()
        .ok_or_else(|| invalid("config has no parent"))?;
    fs::create_dir_all(parent)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.write_all(content.as_bytes())?;
    temp.as_file().sync_all()?;
    match temp.persist_noclobber(path) {
        Ok(_) => Ok(()),
        Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(Error::Io(e.error)),
    }
}

fn configuration_lock(path: &Path) -> Result<fs::File> {
    Ok(fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path.with_extension("toml.lock"))?)
}
/// Read exact member documents under the publication lock; parsing can wait until the revision changes.
pub fn read_source(path: &Path) -> Result<String> {
    let path = std::path::absolute(path)?;
    let lock = configuration_lock(&path)?;
    lock.lock_exclusive()?;
    workspace::recover(&path)?;
    workspace::read(&path)?.encode()
}
