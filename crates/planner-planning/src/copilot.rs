use crate::{Result, array, catalog::StageKey, invalid, object, text};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
pub const CREATOR_ID: &str = "7661";
pub const MAX_SCRIPTS: usize = 100;
pub const MAX_REQUESTS: usize = 200;
pub const MAX_RESPONSE: usize = 4 * 1024 * 1024;
pub const MAX_TOTAL: usize = 16 * 1024 * 1024;
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Script {
    pub id: u64,
    pub document: Value,
}
impl Script {
    pub fn validate(&self) -> Result<()> {
        if self.id == 0 {
            return Err(invalid("positive script ID required"));
        }
        let stage = text(&self.document, "stage_name")?;
        if stage.is_empty()
            || stage.len() > 160
            || !stage
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        {
            return Err(invalid("invalid script stage_name"));
        }
        array(&self.document, "actions")?;
        script_modes(&self.document)?;
        Ok(())
    }
}
pub fn script_modes(script: &Value) -> Result<Vec<bool>> {
    match script
        .get("difficulty")
        .map(Value::as_i64)
        .unwrap_or(Some(0))
    {
        Some(0 | 1) => Ok(vec![false]),
        Some(2) => Ok(vec![true]),
        Some(3) => Ok(vec![false, true]),
        _ => Err(invalid("script difficulty must be 0, 1, 2 or 3")),
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StageDefinition {
    pub stage_id: String,
    pub code: String,
    pub zone_id: String,
    pub difficulty: String,
    pub raid_stage_id: Option<String>,
    pub prerequisites: Vec<(String, String)>,
}
pub fn stage_definitions(
    document: &Value,
    wanted: Option<&[String]>,
) -> Result<BTreeMap<String, StageDefinition>> {
    let stages = object(
        document
            .get("stages")
            .ok_or_else(|| invalid("stages table missing"))?,
    )?;
    let mut selected: BTreeSet<String> = BTreeSet::new();
    if let Some(ids) = wanted {
        for id in ids {
            let stage = stages
                .get(id)
                .filter(|v| v.is_object())
                .ok_or_else(|| invalid(format!("unknown script stage {id}")))?;
            selected.insert(id.clone());
            if let Some(raid) = stage["hardStagedId"].as_str() {
                selected.insert(raid.into());
            }
        }
    }
    let mut output = BTreeMap::new();
    for (id, stage) in stages {
        if wanted.is_some() && !selected.contains(id) {
            continue;
        }
        let difficulty = stage
            .get("difficulty")
            .and_then(Value::as_str)
            .unwrap_or("");
        if !matches!(difficulty, "NORMAL" | "FOUR_STAR") {
            continue;
        }
        let code = text(stage, "code")?;
        let zone_id = text(stage, "zoneId")?;
        if code.is_empty()
            || zone_id.is_empty()
            || stage["stageId"].as_str() != Some(id)
            || stage.get("hardStagedId").is_none()
        {
            return Err(invalid("incomplete stage identity or raid relationship"));
        }
        let raid = stage.get("hardStagedId").unwrap();
        let raid_stage_id = if raid.is_null() {
            None
        } else {
            let raid = raid.as_str().ok_or_else(|| invalid("raid ID"))?;
            let target = stages
                .get(raid)
                .ok_or_else(|| invalid("missing raid stage"))?;
            if target["stageId"].as_str() != Some(raid)
                || target["difficulty"] != "FOUR_STAR"
                || target["code"] != stage["code"]
                || target["zoneId"] != stage["zoneId"]
            {
                return Err(invalid("contradictory raid relationship"));
            }
            Some(raid.into())
        };
        let mut prerequisites = vec![];
        for c in array(stage, "unlockCondition")? {
            let id = text(c, "stageId")?;
            let state = text(c, "completeState")?;
            if !matches!(state.as_str(), "PASS" | "COMPLETE") {
                return Err(invalid("invalid stage prerequisite state"));
            }
            prerequisites.push((id, state));
        }
        output.insert(
            id.clone(),
            StageDefinition {
                stage_id: id.clone(),
                code,
                zone_id,
                difficulty: difficulty.into(),
                raid_stage_id,
                prerequisites,
            },
        );
    }
    Ok(output)
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CopilotTarget {
    pub script_id: u64,
    pub stage_id: String,
    pub code: String,
    pub is_raid: bool,
    pub game_stage_id: String,
}
pub fn targets(
    scripts: &[Script],
    definitions: &BTreeMap<String, StageDefinition>,
) -> Result<Vec<CopilotTarget>> {
    let mut selected: Vec<CopilotTarget> = vec![];
    let mut seen = BTreeSet::new();
    for script in scripts {
        let stage = text(&script.document, "stage_name")?;
        let d = definitions
            .get(&stage)
            .filter(|d| d.difficulty == "NORMAL")
            .ok_or_else(|| invalid(format!("script has no ordinary stage {stage}")))?;
        for raid in script_modes(&script.document)? {
            let target = if raid {
                let Some(raid) = &d.raid_stage_id else {
                    continue;
                };
                raid
            } else {
                &d.stage_id
            };
            if seen.insert((target.clone(), raid)) {
                selected.push(CopilotTarget {
                    script_id: script.id,
                    stage_id: d.stage_id.clone(),
                    code: d.code.clone(),
                    is_raid: raid,
                    game_stage_id: target.clone(),
                });
            }
        }
    }
    let mut groups: Vec<(String, Vec<CopilotTarget>)> = vec![];
    for target in selected {
        if let Some((_, entries)) = groups.iter_mut().find(|(id, _)| id == &target.stage_id) {
            entries.push(target);
        } else {
            groups.push((target.stage_id.clone(), vec![target]));
        }
    }
    let mut output = vec![];
    while !groups.is_empty() {
        let pending: BTreeMap<_, _> = groups
            .iter()
            .flat_map(|(stage, entries)| entries.iter().map(move |t| (&t.game_stage_id, stage)))
            .collect();
        let index = groups
            .iter()
            .position(|(stage, entries)| {
                !entries
                    .iter()
                    .flat_map(|t| &definitions[&t.game_stage_id].prerequisites)
                    .any(|(id, _)| pending.get(id).is_some_and(|owner| *owner != stage))
            })
            .ok_or_else(|| invalid("cyclic copilot target dependencies"))?;
        let (_, mut entries) = groups.remove(index);
        entries.sort_by_key(|t| t.is_raid);
        output.extend(entries);
    }
    Ok(output)
}
pub fn observe_operators(cultivate: &Value, player: &Value) -> Result<BTreeSet<String>> {
    let metadata = object(
        player
            .get("charInfoMap")
            .ok_or_else(|| invalid("owned operator metadata missing"))?,
    )?;
    let mut names = BTreeMap::new();
    for row in metadata.values() {
        let id = text(row, "id")?;
        let name = text(row, "name")?;
        if name.is_empty() {
            return Err(invalid("invalid operator name map"));
        }
        let name = match id.as_str() {
            "char_1001_amiya2" => "阿米娅(近卫)",
            "char_1037_amiya3" => "阿米娅(医疗)",
            _ => &name,
        }
        .to_string();
        names.insert(id, name);
    }
    let mut owned = BTreeSet::new();
    let mut seen = BTreeSet::new();
    for row in array(cultivate, "characters")? {
        let id = text(row, "id")?;
        if !seen.insert(id.clone()) {
            return Err(invalid("duplicate owned operator ID"));
        }
        owned.insert(
            names
                .get(&id)
                .ok_or_else(|| invalid("owned operator cannot be mapped"))?
                .clone(),
        );
    }
    Ok(owned)
}
/// Automatic battle eligibility is checked from Skland before Core formation.
/// Level, module and potential are deliberately outside this policy.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct OperatorRoster(pub BTreeMap<String, OperatorTraining>);
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OperatorTraining {
    pub elite: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<u64>,
    pub skill_level: Option<u64>,
    pub mastery: Vec<Option<u64>>,
}
pub trait OperatorEligibility {
    fn can_use(&self, oper: &Value) -> bool;
    fn names(&self) -> BTreeSet<String>;
}
impl OperatorEligibility for BTreeSet<String> {
    fn can_use(&self, oper: &Value) -> bool {
        oper["name"]
            .as_str()
            .is_some_and(|name| self.contains(name))
    }
    fn names(&self) -> BTreeSet<String> {
        self.clone()
    }
}
impl OperatorEligibility for OperatorRoster {
    fn can_use(&self, oper: &Value) -> bool {
        let Some(actual) = oper["name"].as_str().and_then(|name| self.0.get(name)) else {
            return false;
        };
        let req = &oper["requirements"];
        if !req.is_null() && !req.is_object() {
            return false;
        }
        if actual.elite.is_none_or(|phase| phase > 2) {
            return false;
        }
        let required = |key: &str| -> Option<u64> {
            match req.get(key) {
                None => Some(0),
                Some(v) => match v.as_i64() {
                    Some(-1) => Some(0),
                    Some(n) if n >= 0 => Some(n as u64),
                    _ => None,
                },
            }
        };
        let Some(elite) = required("elite") else {
            return false;
        };
        if elite > 0 && actual.elite.is_none_or(|value| value < elite) {
            return false;
        }
        let skill = match oper.get("skill") {
            None => 1,
            Some(v) => match v.as_u64() {
                Some(0) => 1,
                Some(n @ 1..=3) => n,
                _ => return false,
            },
        };
        // Selected skills must be unlocked, even if a script omits requirements.
        if actual.elite.is_none_or(|phase| phase < skill - 1) {
            return false;
        }
        let Some(required_skill) = required("skill_level").filter(|n| *n <= 10) else {
            return false;
        };
        if required_skill == 0 {
            return true;
        }
        let Some(base) = actual.skill_level.filter(|n| (1..=7).contains(n)) else {
            return false;
        };
        // Copilot encodes mastery I/II/III as 8/9/10. Our policy
        // checks only the common 1..7 skill level, never mastery.
        base >= required_skill.min(7)
    }
    fn names(&self) -> BTreeSet<String> {
        self.0.keys().cloned().collect()
    }
}
pub fn observe_operator_roster(cultivate: &Value, player: &Value) -> Result<OperatorRoster> {
    let owned = observe_operators(cultivate, player)?;
    let metadata = object(&player["charInfoMap"])?;
    let mut values = BTreeMap::new();
    for row in array(cultivate, "characters")? {
        let id = text(row, "id")?;
        let info = metadata
            .values()
            .find(|v| v["id"] == id)
            .ok_or_else(|| invalid("owned operator metadata missing"))?;
        let name = match id.as_str() {
            "char_1001_amiya2" => "阿米娅(近卫)".to_owned(),
            "char_1037_amiya3" => "阿米娅(医疗)".to_owned(),
            _ => text(info, "name")?,
        };
        let skills = row.get("skills").and_then(Value::as_array);
        let actual = OperatorTraining {
            elite: row.get("evolvePhase").and_then(Value::as_u64),
            level: row.get("level").and_then(Value::as_u64),
            skill_level: row.get("mainSkillLevel").and_then(Value::as_u64),
            mastery: skills
                .map(|rows| {
                    rows.iter()
                        .map(|skill| skill.get("level").and_then(Value::as_u64))
                        .collect()
                })
                .unwrap_or_default(),
        };
        if values.insert(name, actual).is_some() {
            return Err(invalid("duplicate owned operator name"));
        }
    }
    if values.keys().cloned().collect::<BTreeSet<_>>() != owned {
        return Err(invalid("owned roster identity differs"));
    }
    Ok(OperatorRoster(values))
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Formation {
    pub document: Value,
    pub missing: Vec<String>,
}
pub fn resolve_formation(
    script: &Value,
    owned: &dyn OperatorEligibility,
    allowance: u8,
) -> Result<Formation> {
    if allowance > 1 {
        return Err(invalid("only zero or one support slot is supported"));
    }
    if script.get("opers").is_none() && script.get("groups").is_none() {
        return Err(invalid("script has no operator requirements"));
    }
    let opers = script
        .get("opers")
        .map(|v| {
            v.as_array()
                .ok_or_else(|| invalid("opers must be an array"))
        })
        .transpose()?
        .cloned()
        .unwrap_or_default();
    let groups = script
        .get("groups")
        .map(|v| {
            v.as_array()
                .ok_or_else(|| invalid("groups must be an array"))
        })
        .transpose()?
        .cloned()
        .unwrap_or_default();
    let mut slots: Vec<Vec<Value>> = opers.iter().map(|v| vec![v.clone()]).collect();
    for group in &groups {
        slots.push(array(group, "opers")?.clone());
    }
    for slot in &slots {
        if slot.is_empty()
            || slot.iter().any(|v| {
                v.get("name")
                    .and_then(Value::as_str)
                    .is_none_or(|s| s.is_empty())
            })
        {
            return Err(invalid("invalid operator slot"));
        }
    }
    fn assign(
        slots: &[Vec<Value>],
        available: &dyn OperatorEligibility,
        support: Option<&str>,
    ) -> BTreeMap<usize, String> {
        fn augment(
            index: usize,
            slots: &[Vec<Value>],
            available: &dyn OperatorEligibility,
            support: Option<&str>,
            assigned: &mut BTreeMap<String, usize>,
            seen: &mut BTreeSet<String>,
        ) -> bool {
            for oper in &slots[index] {
                let name = oper["name"].as_str().unwrap();
                if !available.can_use(oper) && support != Some(name) || !seen.insert(name.into()) {
                    continue;
                }
                let previous = assigned.get(name).copied();
                if previous
                    .is_none_or(|old| augment(old, slots, available, support, assigned, seen))
                {
                    assigned.insert(name.into(), index);
                    return true;
                }
            }
            false
        }
        let mut assigned = BTreeMap::new();
        for index in 0..slots.len() {
            augment(
                index,
                slots,
                available,
                support,
                &mut assigned,
                &mut BTreeSet::new(),
            );
        }
        assigned
            .into_iter()
            .map(|(name, index)| (index, name))
            .collect()
    }
    let mut chosen = assign(&slots, owned, None);
    if chosen.len() < slots.len() && allowance == 1 {
        let mut alternatives = vec![];
        for slot in &slots {
            for oper in slot {
                let name = oper["name"].as_str().unwrap().to_string();
                if !owned.can_use(oper) && !alternatives.contains(&name) {
                    alternatives.push(name);
                }
            }
        }
        for name in alternatives {
            let candidate = assign(&slots, owned, Some(&name));
            if candidate.len() == slots.len() {
                chosen = candidate;
                break;
            }
        }
    }
    if chosen.len() < slots.len() {
        return Err(invalid(
            "cannot form distinct operators within support allowance",
        ));
    }
    let missing = chosen
        .iter()
        .filter_map(|(index, name)| {
            let oper = slots[*index]
                .iter()
                .filter(|v| v["name"].as_str() == Some(name.as_str()))
                .find(|v| owned.can_use(v))
                .or_else(|| {
                    slots[*index]
                        .iter()
                        .find(|v| v["name"].as_str() == Some(name.as_str()))
                })
                .unwrap();
            (!owned.can_use(oper)).then(|| name.clone())
        })
        .collect();
    let mut fixed = script.clone();
    if let Some(groups) = fixed.get_mut("groups").and_then(Value::as_array_mut) {
        for (index, group) in groups.iter_mut().enumerate() {
            let name = &chosen[&(opers.len() + index)];
            let selected = array(group, "opers")?
                .iter()
                .filter(|v| v["name"].as_str() == Some(name))
                .find(|v| owned.can_use(v))
                .or_else(|| {
                    group["opers"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .find(|v| v["name"].as_str() == Some(name))
                })
                .unwrap()
                .clone();
            group["opers"] = json!([selected]);
        }
    }
    Ok(Formation {
        document: fixed,
        missing,
    })
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Collection {
    pub id: u64,
    pub name: String,
    pub creator_id: String,
}
#[derive(Default, Clone, Debug)]
pub struct CopilotSnapshot {
    pub set_pages: Vec<Value>,
    pub sets: BTreeMap<u64, Value>,
    pub scripts: BTreeMap<u64, Value>,
    pub standalone: BTreeMap<StageKey, Script>,
    pub annihilation_pages: Vec<Value>,
    pub failures: BTreeMap<String, String>,
}
#[derive(Default)]
pub struct Budget {
    pub requests: usize,
    pub total: usize,
}
impl Budget {
    pub fn consume(&mut self, v: &Value) -> Result<()> {
        let size = serde_json::to_vec(v)
            .map_err(|_| invalid("source JSON"))?
            .len();
        if self.requests >= MAX_REQUESTS
            || size > MAX_RESPONSE
            || self.total.saturating_add(size) > MAX_TOTAL
        {
            return Err(invalid("copilot source budget exceeded"));
        }
        self.requests += 1;
        self.total += size;
        Ok(())
    }
}
impl CopilotSnapshot {
    pub fn collections(&self, budget: &mut Budget) -> Result<Vec<Collection>> {
        let mut output = vec![];
        let mut seen = BTreeSet::new();
        for page in self.set_pages.iter().take(20) {
            budget.consume(page)?;
            let rows = array(page, "data")?;
            let more = page
                .get("has_next")
                .and_then(Value::as_bool)
                .ok_or_else(|| invalid("set pagination flag"))?;
            if more && rows.is_empty() {
                return Err(invalid("empty continuing set page"));
            }
            for row in rows {
                let id = row
                    .get("id")
                    .and_then(Value::as_u64)
                    .filter(|n| *n > 0)
                    .ok_or_else(|| invalid("set ID"))?;
                let creator_id = text(row, "creator_id")?;
                let name = text(row, "name")?;
                if creator_id != CREATOR_ID || name.is_empty() || !seen.insert(id) {
                    return Err(invalid("set author or pagination identity"));
                }
                output.push(Collection {
                    id,
                    name,
                    creator_id,
                });
            }
            if !more {
                return Ok(output);
            }
        }
        Err(invalid("set pagination incomplete or exceeds 20 pages"))
    }
    pub fn script(&self, id: u64, budget: &mut Budget) -> Result<Script> {
        if let Some(reason) = self.failures.get(&format!("script:{id}")) {
            return Err(invalid(reason));
        }
        let body = self
            .scripts
            .get(&id)
            .ok_or_else(|| invalid(format!("frozen script response missing: {id}")))?;
        budget.consume(body)?;
        let document = if let Some(content) = body.get("content") {
            let content = content
                .as_str()
                .ok_or_else(|| invalid("script content must be JSON text"))?;
            serde_json::from_str(content).map_err(|_| invalid("script content JSON"))?
        } else {
            body.clone()
        };
        let script = Script { id, document };
        script.validate()?;
        Ok(script)
    }
    pub fn set(&self, id: u64, budget: &mut Budget) -> Result<Vec<Script>> {
        if let Some(reason) = self.failures.get(&format!("set:{id}")) {
            return Err(invalid(reason));
        }
        let body = self
            .sets
            .get(&id)
            .ok_or_else(|| invalid(format!("frozen set response missing: {id}")))?;
        budget.consume(body)?;
        let ids = array(body, "copilot_ids")?;
        if ids.is_empty() || ids.len() > MAX_SCRIPTS {
            return Err(invalid("empty or oversized script set"));
        }
        let mut seen = BTreeSet::new();
        let mut scripts = vec![];
        for id in ids {
            let id = id
                .as_u64()
                .filter(|n| *n > 0)
                .ok_or_else(|| invalid("invalid script ID in set"))?;
            if seen.insert(id) {
                scripts.push(self.script(id, budget)?);
            }
        }
        Ok(scripts)
    }
}
#[derive(Clone, Debug)]
pub enum FormationReuse {
    Ready(BTreeMap<u64, Value>),
    Unavailable(&'static str),
}
fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(m) => !m.is_empty(),
    }
}
fn optional_int(v: &Value, k: &str, default: i64) -> Result<i64> {
    v.get(k)
        .map(|v| {
            v.as_i64()
                .ok_or_else(|| invalid("invalid numeric operator requirement"))
        })
        .unwrap_or(Ok(default))
}
pub fn shared_formation(
    scripts: &[Script],
    owned: &dyn OperatorEligibility,
) -> Result<FormationReuse> {
    let mut fixed = BTreeMap::new();
    let mut union: Vec<(String, Value)> = vec![];
    for script in scripts {
        let formation = match resolve_formation(&script.document, owned, 0) {
            Ok(v) => v,
            Err(_) => return Ok(FormationReuse::Unavailable("operators_not_owned")),
        };
        let mut local = formation
            .document
            .get("opers")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for group in formation
            .document
            .get("groups")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            local.push(group["opers"][0].clone());
        }
        for oper in local {
            let name = text(&oper, "name")?;
            if let Some((_, previous)) = union.iter_mut().find(|(n, _)| n == &name) {
                for key in ["skill", "role"] {
                    let a = previous.get(key).cloned().unwrap_or(Value::Null);
                    let b = oper.get(key).cloned().unwrap_or(Value::Null);
                    if truthy(&a) && truthy(&b) && a != b {
                        return Ok(FormationReuse::Unavailable("formation_conflict"));
                    }
                    if truthy(&b) {
                        previous[key] = b;
                    }
                }
                if previous.get("requirements").is_none() {
                    previous["requirements"] = json!({});
                }
                let req = previous.get_mut("requirements").unwrap();
                object(req)?;
                let incoming = oper
                    .get("requirements")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                object(&incoming)?;
                let a = optional_int(req, "module", -1)?;
                let b = optional_int(&incoming, "module", -1)?;
                if a >= 0 && b >= 0 && a != b {
                    return Ok(FormationReuse::Unavailable("formation_conflict"));
                }
                if b >= 0 {
                    req["module"] = json!(b);
                }
                let elite = optional_int(&incoming, "elite", 0)?;
                let level = optional_int(&incoming, "level", 0)?;
                if (elite, level)
                    > (
                        optional_int(req, "elite", 0)?,
                        optional_int(req, "level", 0)?,
                    )
                {
                    req["elite"] = json!(elite);
                    req["level"] = json!(level);
                }
                for key in ["skill_level", "potentiality"] {
                    if incoming.get(key).is_some() {
                        req[key] =
                            json!(optional_int(req, key, 0)?.max(optional_int(&incoming, key, 0)?));
                    }
                }
            } else {
                union.push((name, oper));
            }
        }
        fixed.insert(script.id, formation.document);
    }
    if union.len() > 12 {
        return Ok(FormationReuse::Unavailable("formation_too_large"));
    }
    for doc in fixed.values() {
        for group in doc
            .get("groups")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let group_name = text(group, "name")?;
            let chosen = text(&group["opers"][0], "name")?;
            if union.iter().any(|(n, _)| n == &group_name) && group_name != chosen {
                return Ok(FormationReuse::Unavailable("formation_conflict"));
            }
        }
    }
    for doc in fixed.values_mut() {
        let mut present = BTreeSet::new();
        if doc.get("opers").is_none() {
            doc["opers"] = json!([]);
        }
        for oper in doc.get_mut("opers").and_then(Value::as_array_mut).unwrap() {
            let name = text(oper, "name")?;
            present.insert(name.clone());
            let common = &union.iter().find(|(n, _)| n == &name).unwrap().1;
            for key in ["skill", "role", "requirements"] {
                if let Some(v) = common.get(key) {
                    oper[key] = v.clone();
                }
            }
        }
        if let Some(groups) = doc.get_mut("groups").and_then(Value::as_array_mut) {
            for group in groups {
                let oper = &mut group["opers"][0];
                let name = text(oper, "name")?;
                present.insert(name.clone());
                let common = &union.iter().find(|(n, _)| n == &name).unwrap().1;
                for key in ["skill", "role", "requirements"] {
                    if let Some(v) = common.get(key) {
                        oper[key] = v.clone();
                    }
                }
            }
        }
        for (name, oper) in &union {
            if !present.contains(name) {
                let mut added = oper.clone();
                added.as_object_mut().unwrap().remove("skill_usage");
                added.as_object_mut().unwrap().remove("skill_times");
                doc["opers"].as_array_mut().unwrap().push(added);
            }
        }
    }
    Ok(FormationReuse::Ready(fixed))
}
/// Decode an actual source HTTP body before placing its data in a snapshot.
/// Transport, caching and retries remain the caller's responsibility.
pub fn decode_api_response(bytes: &[u8]) -> Result<Value> {
    if bytes.len() > MAX_RESPONSE {
        return Err(invalid("copilot API response exceeds per-response budget"));
    }
    let response: Value =
        serde_json::from_slice(bytes).map_err(|_| invalid("copilot API response JSON"))?;
    if response.get("status_code").and_then(Value::as_i64) != Some(200)
        || !response.get("data").is_some_and(Value::is_object)
    {
        return Err(invalid("copilot API reported failure or malformed data"));
    }
    Ok(response["data"].clone())
}
