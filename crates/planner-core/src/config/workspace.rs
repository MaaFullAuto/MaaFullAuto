//! Public daemon/profile documents compile into the frozen execution model.
pub mod planning;
use super::*;
pub use planning::{Planning, Scheme};
use serde_json::json;

pub const DEFAULT_CONFIG: &str = include_str!("../../../../example.toml");

const MAX_ACCOUNTS: usize = 100;
const MAX_WORKSPACE_BYTES: usize = 2 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Daemon {
    pub mumu: Option<PathBuf>,
    pub planning: Planning,
    pub runtime_directory: PathBuf,
    pub auth_directory: PathBuf,
    pub maintenance: bool,
    pub maintenance_time: String,
    pub cleanup: bool,
    pub web_host: std::net::Ipv4Addr,
    pub web_port: u16,
    pub web_trust_loopback_proxy: bool,
    pub execution_timeout: u32,
    pub touch_mode: String,
    pub core_mode: CoreMode,
    pub ocr: Option<Ocr>,
    #[serde(flatten)]
    pub policy: Policy,
    pub cache: CachePolicy,
    pub retention: RetentionPolicy,
    pub advanced: Advanced,
}
impl Default for Daemon {
    fn default() -> Self {
        Self {
            mumu: None,
            planning: Planning::default(),
            runtime_directory: "runtimes".into(),
            auth_directory: "auth".into(),
            maintenance: false,
            maintenance_time: "11:00".into(),
            cleanup: true,
            web_host: std::net::Ipv4Addr::LOCALHOST,
            web_port: 8765,
            web_trust_loopback_proxy: false,
            execution_timeout: timeout(),
            touch_mode: "MiniTouch".into(),
            core_mode: CoreMode::Patched,
            ocr: None,
            policy: Policy::default(),
            cache: CachePolicy::default(),
            retention: RetentionPolicy::default(),
            advanced: Advanced::default(),
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CachePolicy {
    pub apk_days: u32,
    pub download_days: u32,
    pub cache_days: u32,
    pub core_keep: u32,
}
impl Default for CachePolicy {
    fn default() -> Self {
        Self {
            apk_days: 1,
            download_days: 3,
            cache_days: 3,
            core_keep: 1,
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RetentionPolicy {
    pub log_days: u32,
    pub history_days: u32,
    pub diagnostics_days: u32,
}
impl Default for RetentionPolicy {
    fn default() -> Self {
        Self {
            log_days: 7,
            history_days: 14,
            diagnostics_days: 7,
        }
    }
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Advanced {
    pub resource_directory: Option<PathBuf>,
    pub adb: Option<PathBuf>,
    pub graph_overrides: Option<PathBuf>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Account {
    pub name: String,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub emulator: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub character: Option<String>,
    #[serde(default = "official")]
    pub client: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub schemes: Vec<Scheme>,
    #[serde(flatten)]
    pub policy: Policy,
}
fn official() -> String {
    "Official".into()
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Business {
    Fight,
    Clearance,
    Credit,
    Recruit,
    Rewards,
    Infrast,
    Sss,
    StrongholdProtocol,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SssCandidate {
    pub name: String,
    pub skill: u8,
}
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Sss {
    file: Option<PathBuf>,
    #[serde(default)]
    tool_men: BTreeMap<String, Vec<SssCandidate>>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InventoryPolicy {
    pub chips: ChipTargets,
    pub purchase_certificates: u64,
    pub lmd: u64,
    pub skill_summaries: [u64; 3],
    pub carbons: [u64; 3],
    pub materials: BTreeMap<String, StockTarget>,
}
impl InventoryPolicy {
    pub fn expand(&self) -> InventoryConfig {
        InventoryConfig {
            chips: self.chips.expand(),
            purchase_certificates: self.purchase_certificates,
            lmd: self.lmd,
            skill_summaries: self.skill_summaries,
            carbons: self.carbons,
            materials: self.materials.clone(),
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Fight {
    pub annihilation: bool,
    #[serde(default)]
    pub sss: bool,
    pub medicine: Option<u32>,
    pub originium: Option<u32>,
    pub priority: Vec<FightPriority>,
    #[serde(default)]
    pub material_stages: OrderedStringMap,
    pub fallback_stages: Vec<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ChipTargets {
    All(u64),
    Named(OrderedTargets),
}
impl ChipTargets {
    pub fn expand(&self) -> OrderedTargets {
        match self {
            Self::All(count) => OrderedTargets(
                CHIP_ITEM_IDS
                    .iter()
                    .map(|id| ((*id).into(), *count))
                    .collect(),
            ),
            Self::Named(items) => items.clone(),
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Sidestory {
    pub shop_blacklist: Vec<String>,
}
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct EffectiveSidestory {
    shop_blacklist: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InfrastInventory {
    pub rock_exit: u64,
    pub rock_enter: u64,
    pub device_exit: u64,
    pub device_enter: u64,
    pub lmd_min: u64,
    pub gold_low: u64,
    pub gold_high: u64,
    pub shards_low: u64,
    pub shards_high: u64,
}
impl InfrastInventory {
    pub fn validate(&self) -> Result<()> {
        if self.rock_exit == 0
            || self.rock_enter <= self.rock_exit
            || self.device_exit == 0
            || self.device_enter <= self.device_exit
            || self.gold_low >= self.gold_high
            || self.shards_low >= self.shards_high
        {
            return Err(invalid("invalid base inventory hysteresis/reserves"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Credit {
    support_battle: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
enum Facility {
    Trade,
    Mfg,
    Control,
    Power,
    Office,
    Reception,
    Recycle,
    Processing,
    Training,
    Dorm,
    AssistantChange,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Infrast {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<PathBuf>,
    #[serde(default)]
    pub plans: BTreeMap<String, PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_index: Option<PlanIndex>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    facility_order: Option<Vec<Facility>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub processing: Option<Processing>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inventory: Option<InfrastInventory>,
}

/// Keep omission distinct from explicit false, zero, or empty collections until inheritance is resolved.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Policy {
    #[serde(skip_serializing_if = "CoreParameters::is_empty")]
    pub core: CoreParameters,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inventory: Option<toml::Table>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fight: Option<toml::Table>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sidestory: Option<toml::Table>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credit: Option<toml::Table>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub infrast: Option<toml::Table>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sss: Option<toml::Table>,
}
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Effective {
    inventory: InventoryPolicy,
    fight: Fight,
    sidestory: EffectiveSidestory,
    credit: Credit,
    infrast: Option<Infrast>,
    sss: Option<Sss>,
}
fn merge_policy(into: &mut serde_json::Value, patch: serde_json::Value) {
    match (into, patch) {
        (serde_json::Value::Object(into), serde_json::Value::Object(fields)) => {
            // Selecting a new base mode also cancels the inherited opposite mode.
            if fields.contains_key("file") {
                into.remove("plans");
            }
            if fields
                .get("plans")
                .and_then(serde_json::Value::as_object)
                .is_some_and(|plans| !plans.is_empty())
            {
                into.remove("file");
            }
            for (key, value) in fields {
                if matches!(
                    key.as_str(),
                    "chips" | "plans" | "strategy" | "material_stages"
                ) || (key == "tool_men" && value.as_object().is_some_and(|map| map.is_empty()))
                {
                    into.insert(key, value);
                } else {
                    merge_policy(into.entry(key).or_insert(serde_json::Value::Null), value);
                }
            }
        }
        (into, value) => *into = value,
    }
}
impl Policy {
    fn business_value(&self, base: &Path) -> Result<serde_json::Value> {
        let mut value = json!({});
        for (name, table) in [
            ("inventory", &self.inventory),
            ("fight", &self.fight),
            ("sidestory", &self.sidestory),
            ("credit", &self.credit),
            ("infrast", &self.infrast),
            ("sss", &self.sss),
        ] {
            if let Some(table) = table {
                value[name] = toml_table_to_json(table)?;
            }
        }
        if let Some(infrast) = &self.infrast
            && infrast.contains_key("file")
            && infrast
                .get("plans")
                .and_then(toml::Value::as_table)
                .is_some_and(|plans| !plans.is_empty())
        {
            return Err(invalid(
                "infrast file and expert plans are mutually exclusive in one layer",
            ));
        }
        if let Some(targets) = self
            .inventory
            .as_ref()
            .and_then(|v| v.get("chips"))
            .and_then(toml::Value::as_table)
            && targets.keys().any(|name| {
                !nonempty(name)
                    || name.trim() != name
                    || name.chars().any(char::is_control)
                    || name.bytes().all(|b| b.is_ascii_digit())
            })
        {
            return Err(invalid("chip targets must use display names"));
        }
        if let Some(materials) = self
            .inventory
            .as_ref()
            .and_then(|v| v.get("materials"))
            .and_then(toml::Value::as_table)
            && materials.keys().any(|name| {
                !nonempty(name)
                    || name.trim() != name
                    || name.chars().any(char::is_control)
                    || name.bytes().all(|b| b.is_ascii_digit())
            })
        {
            return Err(invalid(
                "inventory material targets must use display names or tiers",
            ));
        }
        if let Some(stages) = self
            .fight
            .as_ref()
            .and_then(|v| v.get("material_stages"))
            .and_then(toml::Value::as_table)
            && stages.keys().any(|name| {
                !nonempty(name)
                    || name.trim() != name
                    || name.chars().any(char::is_control)
                    || name.bytes().all(|b| b.is_ascii_digit())
            })
        {
            return Err(invalid("fight material_stages must use display names"));
        }
        fn resolve(value: &mut serde_json::Value, base: &Path) -> Result<()> {
            if let Some(text) = value.as_str() {
                if text.is_empty() {
                    return Err(invalid("path cannot be empty"));
                }
                let mut path = PathBuf::from(text);
                if text == "~" || text.starts_with("~/") || text.starts_with("~\\") {
                    let home = std::env::var_os("USERPROFILE")
                        .or_else(|| std::env::var_os("HOME"))
                        .ok_or_else(|| invalid("home directory unavailable"))?;
                    path = PathBuf::from(home).join(text.get(2..).unwrap_or(""));
                }
                if !path.is_absolute() {
                    path = base.join(path);
                }
                *value = json!(path);
            }
            Ok(())
        }
        if let Some(infrast) = value.get_mut("infrast") {
            if let Some(file) = infrast.get_mut("file") {
                resolve(file, base)?;
            }
            if let Some(plans) = infrast
                .get_mut("plans")
                .and_then(serde_json::Value::as_object_mut)
            {
                for path in plans.values_mut() {
                    resolve(path, base)?;
                }
            }
        }
        if let Some(file) = value.get_mut("sss").and_then(|table| table.get_mut("file")) {
            resolve(file, base)?;
        }
        Ok(value)
    }
}
fn effective(value: &serde_json::Value) -> Result<Effective> {
    let policy: Effective = serde_json::from_value(value.clone())?;
    validate_fallback_stages(&policy.fight.fallback_stages)?;
    if !unique(&policy.fight.priority)
        || policy.fight.material_stages.iter().any(|(item, stage)| {
            !nonempty(item)
                || item.trim() != item
                || item.chars().any(char::is_control)
                || item.bytes().all(|b| b.is_ascii_digit())
                || !valid_fallback_stage(stage)
        })
        || policy.fight.medicine.is_some_and(|n| n > i32::MAX as u32)
        || policy.fight.originium.is_some_and(|n| n > i32::MAX as u32)
        || !unique(&policy.sidestory.shop_blacklist)
        || policy.sidestory.shop_blacklist.iter().any(|v| !nonempty(v))
    {
        return Err(invalid("invalid inherited fight or sidestory policy"));
    }
    policy.inventory.expand().validate()?;
    if let Some(inventory) = policy.infrast.as_ref().and_then(|v| v.inventory.as_ref()) {
        inventory.validate()?;
    }
    Ok(policy)
}

impl Effective {
    /// Compile the ordered business list once for this account and period. The task params
    /// are the native defaults for this use, before live decisions and final Core overrides.
    fn tasks(&self, businesses: &[Business]) -> Result<Vec<Task>> {
        let mut tasks = Vec::new();
        for business in businesses {
            let task = match business {
                Business::Fight => {
                    if self.fight.annihilation {
                        let mut delegation = Task::new("Fight", [("stage", json!("Annihilation"))]);
                        delegation.strategy = Strategy::Expert;
                        tasks.push(delegation);
                    }
                    if self.fight.sss && !businesses.contains(&Business::Sss) {
                        let mut sss = Task::new("SSSCopilot", []);
                        sss.strategy = Strategy::Expert;
                        if let Some(settings) = self.sss.as_ref() {
                            sss.file = settings.file.clone();
                            if !settings.tool_men.is_empty() {
                                sss.sss_tool_men = Some(settings.tool_men.clone());
                            }
                        }
                        tasks.push(sss);
                    }
                    let mut task = Task::new("Fight", []);
                    if let Some(medicine) = self.fight.medicine {
                        task.params.insert("medicine".into(), medicine.into());
                    }
                    if let Some(stone) = self.fight.originium {
                        task.params.insert("stone".into(), stone.into());
                    }
                    task.strategy = Strategy::Expert;
                    task.priority = Some(self.fight.priority.clone());
                    task.material_stages = Some(self.fight.material_stages.clone());
                    task.fallback_stages = Some(self.fight.fallback_stages.clone());
                    task
                }
                Business::Clearance => Task::new("Clearance", []),
                Business::Credit => Task::new(
                    "Mall",
                    [("credit_fight", json!(self.credit.support_battle))],
                ),
                Business::Recruit => Task::new("Recruit", []),
                Business::Rewards => Task::new("Award", []),
                Business::StrongholdProtocol => Task::new(
                    "StrongholdProtocol",
                    [
                        ("mode", json!("score")),
                        ("runs", json!(1)),
                        ("attempts", json!(1)),
                    ],
                ),
                Business::Sss => {
                    let mut task = Task::new("SSSCopilot", []);
                    if let Some(settings) = self.sss.as_ref() {
                        task.file = settings.file.clone();
                        if !settings.tool_men.is_empty() {
                            task.sss_tool_men = Some(settings.tool_men.clone());
                        }
                    }
                    task
                }
                Business::Infrast => {
                    let infrast = self.infrast.as_ref().ok_or_else(|| {
                        invalid("infrast business requires a profile infrast policy")
                    })?;
                    if infrast.file.is_none() && infrast.plans.is_empty() {
                        return Err(invalid("infrast needs a plan file or four expert plans"));
                    }
                    let facilities = infrast.facility_order.as_ref().ok_or_else(|| {
                        invalid("infrast business requires infrast.facility_order")
                    })?;
                    let mut task = Task::new(
                        "Infrast",
                        [
                            ("mode", json!(crate::maa_task::CUSTOM_INFRAST_MODE)),
                            ("facility", json!(facilities)),
                        ],
                    );
                    if !infrast.plans.is_empty() {
                        if infrast.inventory.is_none() {
                            return Err(invalid("expert plans require infrast.inventory"));
                        }
                        task.strategy = Strategy::Expert;
                    }
                    // business_value resolved each file relative to the layer that supplied it.
                    task.file.clone_from(&infrast.file);
                    task.files.clone_from(&infrast.plans);
                    task.plan_index.clone_from(&infrast.plan_index);
                    task.processing.clone_from(&infrast.processing);
                    task
                }
            };
            tasks.push(task);
        }
        Ok(tasks)
    }
}

/// Lossless, deterministic transport/archive representation; never written as config.toml.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Documents {
    pub daemon: String,
    pub accounts: BTreeMap<String, String>,
}
struct SchemePatch<'a> {
    profile: &'a str,
    scheme: &'a str,
    tasks: Option<&'a [Business]>,
    policy: Option<&'a Policy>,
}

impl Documents {
    /// Construct a workspace from a user-facing root document and its account files.
    pub fn for_files(
        path: &Path,
        daemon: &str,
        profiles: Option<BTreeMap<String, String>>,
    ) -> Result<Self> {
        let accounts = match profiles {
            Some(files) => files,
            None => read_accounts(path, daemon.len())?,
        };
        Ok(Self {
            daemon: daemon.to_owned(),
            accounts,
        })
    }
    pub fn encode(&self) -> Result<String> {
        toml::to_string(self).map_err(|e| invalid(e.to_string()))
    }
    pub fn decode(content: &str) -> Result<Self> {
        Ok(toml::from_str(content.trim_start_matches('\u{feff}'))?)
    }
    pub fn compile(&self, path: &Path) -> Result<Config> {
        self.compile_inner(path, None)
    }

    pub fn compile_scheme_override(
        &self,
        path: &Path,
        profile: &str,
        scheme: &str,
        tasks: Option<&[Business]>,
        policy: Option<&Policy>,
    ) -> Result<Schedule> {
        let mut config = self.compile_inner(
            path,
            Some(SchemePatch {
                profile,
                scheme,
                tasks,
                policy,
            }),
        )?;
        let path = std::path::absolute(path)?;
        config.resolve_paths(
            path.parent()
                .ok_or_else(|| invalid("config has no parent"))?,
        )?;
        let id = schedule_id(profile, scheme);
        config
            .schedules
            .into_iter()
            .find(|schedule| schedule.id == id)
            .ok_or_else(|| invalid("override references a missing account scheme"))
    }

    fn compile_inner(&self, path: &Path, patch: Option<SchemePatch<'_>>) -> Result<Config> {
        if self.accounts.len() > MAX_ACCOUNTS
            || self.daemon.len() + self.accounts.values().map(String::len).sum::<usize>()
                > MAX_WORKSPACE_BYTES
        {
            return Err(invalid("configuration workspace exceeds budget"));
        }
        let daemon: Daemon = toml::from_str(self.daemon.trim_start_matches('\u{feff}'))?;
        let base = std::path::absolute(path)?.parent().unwrap().to_path_buf();
        let defaults = daemon.policy.business_value(&base)?;
        effective(&defaults)?;
        if daemon.execution_timeout == 0
            || !matches!(
                daemon.touch_mode.to_lowercase().as_str(),
                "minitouch" | "maatouch" | "adb"
            )
        {
            return Err(invalid("invalid daemon execution environment"));
        }
        if let Some(Ocr::Gpu(adapter)) = &daemon.ocr {
            adapter.validate().map_err(invalid)?;
        }
        if [
            daemon.cache.apk_days,
            daemon.cache.download_days,
            daemon.cache.cache_days,
        ]
        .iter()
        .any(|days| !(1..=3650).contains(days))
            || !(1..=100).contains(&daemon.cache.core_keep)
        {
            return Err(invalid(
                "cache retention days must be 1..3650; core_keep 1..100",
            ));
        }
        if ![daemon.retention.log_days, daemon.retention.history_days]
            .iter()
            .all(|days| (1..=3650).contains(days))
            || daemon.retention.diagnostics_days > 3650
        {
            return Err(invalid(
                "retention log_days/history_days must be 1..3650; diagnostics_days 0..3650",
            ));
        }
        let mut config = Config {
            profiles: vec![],
            queues: Vec::new(),
            mumu: Mumu { path: daemon.mumu },
            maa_core: MaaCore {
                directory: daemon.runtime_directory,
                core_mode: daemon.core_mode,
                resource_dir: daemon.advanced.resource_directory,
                adb_path: daemon.advanced.adb,
                graph_overrides: daemon.advanced.graph_overrides,
                touch_mode: daemon.touch_mode.clone(),
                ocr: daemon.ocr.clone(),
            },
            skland: Skland {
                auth_dir: daemon.auth_directory,
            },
            schedules: vec![],
            game_update: GameUpdate {
                enabled: daemon.maintenance,
                time: daemon.maintenance_time,
                ..GameUpdate::default()
            },
            cleanup: Cleanup {
                enabled: daemon.cleanup,
                apk_days: daemon.cache.apk_days,
                download_days: daemon.cache.download_days,
                cache_days: daemon.cache.cache_days,
                core_keep: daemon.cache.core_keep,
                log_days: daemon.retention.log_days,
                history_days: daemon.retention.history_days,
                diagnostics_days: daemon.retention.diagnostics_days,
            },
        };
        let profile_dir = std::path::absolute(path)?
            .parent()
            .unwrap()
            .join("profiles");
        let mut names = BTreeSet::new();
        for (name, content) in &self.accounts {
            if !safe_filename_stem(name) || !names.insert(name.to_lowercase()) {
                return Err(invalid("invalid or case-aliased profile filename"));
            }
            let account: Account = toml::from_str(content.trim_start_matches('\u{feff}'))?;
            if account.name != *name {
                return Err(invalid("profile name must match its filename"));
            }
            if account.client != "Official" {
                return Err(invalid("unsupported game client"));
            }
            let mut profile_defaults = defaults.clone();
            merge_policy(
                &mut profile_defaults,
                account.policy.business_value(&profile_dir)?,
            );
            let account_core = daemon.policy.core.with_overrides(&account.policy.core);
            effective(&profile_defaults)?;
            let mut ids = BTreeSet::new();
            config.profiles.push(Profile {
                name: name.clone(),
                enabled: account.enabled,
                emulator_name: account.emulator.clone(),
                emulator_peers: Vec::new(),
                character_name: account.character.clone(),
            });
            for scheme in &account.schemes {
                let (tasks, patch_policy) = patch
                    .as_ref()
                    .filter(|patch| patch.profile == name && patch.scheme == scheme.id)
                    .map_or((None, None), |patch| (patch.tasks, patch.policy));
                let tasks = tasks.unwrap_or(&scheme.tasks);
                let mut resolved = profile_defaults.clone();
                merge_policy(&mut resolved, scheme.policy.business_value(&profile_dir)?);
                let mut core = account_core.with_overrides(&scheme.policy.core);
                if let Some(patch) = patch_policy {
                    merge_policy(&mut resolved, patch.business_value(&profile_dir)?);
                    core = core.with_overrides(&patch.core);
                }
                let policy = effective(&resolved)?;
                if !planning::valid_planning_id(&scheme.id)
                    || scheme.id.chars().count() > 60
                    || !ids.insert(scheme.id.clone())
                    || !unique(tasks)
                {
                    return Err(invalid("invalid or duplicate account scheme or business"));
                }
                let mut options = CoreOptions {
                    ocr: daemon.ocr.clone(),
                    ..CoreOptions::default()
                };
                options
                    .instance_options
                    .insert("touch_mode".into(), json!(daemon.touch_mode.to_lowercase()));
                config.schedules.push(Schedule {
                    id: schedule_id(name, &scheme.id),
                    timetable: None,
                    profiles: vec![name.clone()],
                    times: vec![],
                    enabled: false,
                    weekdays: weekdays(),
                    execution_timeout: daemon.execution_timeout,
                    client_type: Some(account.client.clone()),
                    session: Session::for_client(&account.client),
                    tasks: policy.tasks(tasks)?,
                    options,
                    core,
                    sidestory: Sidestory {
                        shop_blacklist: policy.sidestory.shop_blacklist,
                    },
                    inventory: policy.inventory.expand(),
                    infrast_inventory: policy.infrast.as_ref().and_then(|p| p.inventory.clone()),
                });
            }
        }
        let mut planning = daemon.planning;
        planning.append_members();
        planning.compile(&mut config)?;
        config.validate()?;
        Ok(config)
    }
}
pub fn schedule_id(profile: &str, local: &str) -> String {
    format!("{}--{local}", &revision(profile.as_bytes())[..12])
}
pub(crate) fn no_link(path: &Path) -> Result<()> {
    if let Ok(meta) = fs::symlink_metadata(path) {
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if meta.file_attributes() & 0x400 != 0 {
                return Err(invalid("configuration reparse point"));
            }
        }
        if meta.file_type().is_symlink() {
            return Err(invalid("configuration symlink"));
        }
    }
    Ok(())
}
pub fn read(path: &Path) -> Result<Documents> {
    no_link(path)?;
    if fs::metadata(path)?.len() > MAX_WORKSPACE_BYTES as u64 {
        return Err(invalid("daemon configuration exceeds budget"));
    }
    let daemon = fs::read_to_string(path)?;
    let accounts = read_accounts(path, daemon.len())?;
    Ok(Documents { daemon, accounts })
}
fn profile_file(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("toml"))
}
pub(super) fn read_accounts(path: &Path, mut bytes: usize) -> Result<BTreeMap<String, String>> {
    let directory = path
        .parent()
        .ok_or_else(|| invalid("config parent"))?
        .join("profiles");
    no_link(&directory)?;
    let mut accounts = BTreeMap::new();
    if directory.try_exists()? {
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            let path = entry.path();
            if !profile_file(&path) {
                continue;
            }
            no_link(&path)?;
            let name = path
                .file_stem()
                .and_then(|v| v.to_str())
                .ok_or_else(|| invalid("profile filename"))?
                .to_owned();
            if !path.is_file() || fs::metadata(&path)?.len() > MAX_WORKSPACE_BYTES as u64 {
                return Err(invalid("invalid/oversized profile file"));
            }
            let content = fs::read_to_string(&path)?;
            bytes += content.len();
            if accounts.len() >= MAX_ACCOUNTS || bytes > MAX_WORKSPACE_BYTES {
                return Err(invalid("configuration workspace exceeds budget"));
            }
            accounts.insert(name, content);
        }
    }
    Ok(accounts)
}
fn write(path: &Path, content: &str) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| invalid("configuration parent"))?;
    fs::create_dir_all(parent)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.write_all(content.as_bytes())?;
    temp.as_file().sync_all()?;
    temp.persist(path).map_err(|e| Error::Io(e.error))?;
    #[cfg(unix)]
    fs::File::open(parent)?.sync_all()?;
    Ok(())
}
/// All readers finish a durable publication before reading any member file.
pub(super) fn recover(path: &Path) -> Result<()> {
    let pending = path.with_extension("pending.json");
    if !pending.exists() {
        return Ok(());
    }
    let documents: Documents = serde_json::from_slice(&fs::read(&pending)?)?;
    documents.compile(path)?;
    let directory = path.parent().unwrap().join("profiles");
    no_link(&directory)?;
    fs::create_dir_all(&directory)?;
    for (name, content) in &documents.accounts {
        let file = directory.join(format!("{name}.toml"));
        no_link(&file)?;
        write(&file, content)?;
    }
    for entry in fs::read_dir(&directory)? {
        let file = entry?.path();
        if profile_file(&file)
            && file
                .file_stem()
                .and_then(|v| v.to_str())
                .is_some_and(|v| !documents.accounts.contains_key(v))
        {
            no_link(&file)?;
            fs::remove_file(file)?;
        }
    }
    write(path, &documents.daemon)?;
    #[cfg(unix)]
    fs::File::open(&directory)?.sync_all()?;
    fs::remove_file(pending)?;
    #[cfg(unix)]
    fs::File::open(path.parent().unwrap())?.sync_all()?;
    Ok(())
}
pub(super) fn publish(path: &Path, documents: &Documents) -> Result<()> {
    documents.compile(path)?;
    write(
        &path.with_extension("pending.json"),
        &serde_json::to_string(documents)?,
    )?;
    recover(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn core_mode_defaults_to_patched_and_rejects_removed_core_library() {
        let root = tempfile::tempdir().unwrap();
        let config_path = root.path().join("config.toml");
        let default_docs = Documents {
            daemon: DEFAULT_CONFIG.into(),
            accounts: BTreeMap::new(),
        };
        let default_snap = Snapshot::parse(&default_docs.encode().unwrap(), &config_path).unwrap();
        assert_eq!(default_snap.config.maa_core.core_mode, CoreMode::Patched);

        let official_docs = Documents {
            daemon: format!("core_mode = \"official\"\n{DEFAULT_CONFIG}"),
            accounts: BTreeMap::new(),
        };
        let official_snap =
            Snapshot::parse(&official_docs.encode().unwrap(), &config_path).unwrap();
        assert_eq!(official_snap.config.maa_core.core_mode, CoreMode::Official);

        let legacy_docs = Documents {
            daemon: format!(
                "{DEFAULT_CONFIG}\n[advanced]\ncore_library = \"custom/MaaCore.dll\"\n"
            ),
            accounts: BTreeMap::new(),
        };
        assert!(Snapshot::parse(&legacy_docs.encode().unwrap(), &config_path).is_err());
    }
    #[test]
    fn advanced_graph_overrides_requires_an_absolute_path() {
        let root = tempfile::tempdir().unwrap();
        let config_path = root.path().join("config.toml");
        let path = root.path().join("custom graphs");
        let mut advanced = toml::Table::new();
        advanced.insert(
            "graph_overrides".into(),
            toml::Value::try_from(&path).unwrap(),
        );
        let mut documents = Documents {
            daemon: format!(
                "{DEFAULT_CONFIG}\n[advanced]\n{}",
                toml::to_string(&advanced).unwrap()
            ),
            accounts: BTreeMap::new(),
        };
        let snapshot = Snapshot::parse(&documents.encode().unwrap(), &config_path).unwrap();
        assert_eq!(snapshot.config.maa_core.graph_overrides, Some(path));
        documents.daemon =
            format!("{DEFAULT_CONFIG}\n[advanced]\ngraph_overrides = 'relative/graphs'\n");
        let error = Snapshot::parse(&documents.encode().unwrap(), &config_path).unwrap_err();
        assert!(error.to_string().contains("advanced.graph_overrides"));
    }
}
