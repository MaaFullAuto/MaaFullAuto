use crate::{Error, Result, field};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
fn decode<T: serde::de::DeserializeOwned>(v: &Value) -> Result<T> {
    Ok(serde_json::from_value(v.clone())?)
}
fn int(v: &Value, k: &str) -> Result<i64> {
    field(v, k)?.as_i64().ok_or_else(|| Error::Data(k.into()))
}
fn float(v: &Value, k: &str) -> Result<f64> {
    field(v, k)?.as_f64().ok_or_else(|| Error::Data(k.into()))
}
fn array<'a>(v: &'a Value, k: &str) -> Result<&'a Vec<Value>> {
    field(v, k)?.as_array().ok_or_else(|| Error::Data(k.into()))
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Binding {
    pub uid: String,
    #[serde(flatten)]
    pub fields: BTreeMap<String, Value>,
}
impl Binding {
    pub fn name(&self) -> &str {
        for key in ["nickName", "nickname", "name", "channelName"] {
            if let Some(s) = self
                .fields
                .get(key)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                return s;
            }
        }
        &self.uid
    }
    pub fn select<'a>(bindings: &'a [Self], name: Option<&str>) -> Result<&'a Self> {
        if let Some(name) = name {
            let expected = name.to_lowercase();
            bindings
                .iter()
                .find(|b| b.name().to_lowercase() == expected)
                .ok_or_else(|| {
                    Error::Data(format!(
                        "requested character is not bound; available: {}",
                        bindings
                            .iter()
                            .map(Self::name)
                            .collect::<Vec<_>>()
                            .join(", ")
                    ))
                })
        } else {
            bindings
                .first()
                .ok_or_else(|| Error::Data("no Arknights character bound".into()))
        }
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CharacterInfo {
    pub name: String,
    pub uid: String,
    pub cultivate: Value,
    pub player_info: Value,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capacity {
    pub current: i64,
    pub total: i64,
}
pub type Progress = Capacity;
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OperatorInfo {
    pub evolve: i64,
    pub mastery_levels: Vec<i64>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SanityStatus {
    pub sanity: Capacity,
    pub full_at: i64,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MissionStatus {
    pub daily: Progress,
    pub weekly: Progress,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RoutineStatus {
    pub annihilation: Progress,
    pub annihilation_reset_at: i64,
    pub sss_instrument: Progress,
    pub sss_component: Progress,
    pub sss_reset_at: i64,
    #[serde(default)]
    pub sss_records: BTreeMap<String, i64>,
}
impl RoutineStatus {
    pub fn sss_reward_complete(&self) -> bool {
        self.sss_instrument.total > 0
            && self.sss_component.total > 0
            && self.sss_instrument.current >= self.sss_instrument.total
            && self.sss_component.current >= self.sss_component.total
    }

    /// Number of 6-floor PRTS proxy runs still needed to cap small-cycle SSS rewards (0..=2).
    pub fn sss_proxy_runs_needed(&self) -> u8 {
        if self.sss_reward_complete() {
            return 0;
        }
        let rem_comp = self
            .sss_component
            .total
            .saturating_sub(self.sss_component.current)
            .max(0) as u64;
        let rem_inst = self
            .sss_instrument
            .total
            .saturating_sub(self.sss_instrument.current)
            .max(0) as u64;
        let comp_half = (self.sss_component.total / 2).max(1) as u64;
        let inst_half = (self.sss_instrument.total / 2).max(1) as u64;
        let need_comp = rem_comp.div_ceil(comp_half);
        let need_inst = rem_inst.div_ceil(inst_half);
        need_comp.max(need_inst).clamp(1, 2) as u8
    }
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RecruitStatus {
    pub is_idle: bool,
    pub finish_at: Option<i64>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RecruitOverview {
    pub recruits: Vec<RecruitStatus>,
    pub refresh: Capacity,
    pub refresh_at: Option<i64>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Mastery {
    pub trainee_name: String,
    pub skill_id: usize,
    pub skill_mastery_level: usize,
    pub trainer_name: Option<String>,
    pub speed: f64,
    pub progress: Progress,
    pub remain_seconds: i64,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct InfrastOverview {
    pub drones: Capacity,
    pub drones_full_in: i64,
    pub exhausted_operators: Vec<String>,
    pub mastery: Option<Mastery>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AccountOverview {
    pub sanity: SanityStatus,
    pub mission: MissionStatus,
    pub routine: RoutineStatus,
    pub recruit: RecruitOverview,
    pub infrast: InfrastOverview,
}
/// The game week resets on Monday 04:00 UTC+8, including the boundary instant.
pub fn annihilation_reset_at(now: i64) -> i64 {
    // Epoch Thursday; business day starts 20:00 UTC on the preceding date.
    let business_day = (now + 4 * 3600).div_euclid(86400);
    let monday_index = (business_day + 3).rem_euclid(7);
    (business_day + 7 - monday_index) * 86400 - 4 * 3600
}
impl CharacterInfo {
    /// Raw item IDs are preserved even if absent from the frozen name catalog.
    pub fn inventory(&self) -> Result<BTreeMap<String, i64>> {
        array(&self.cultivate, "items")?
            .iter()
            .map(|v| {
                // The cultivate endpoint sends decimal strings for counts.
                // Keep support for JSON integers as well.
                let value = field(v, "count")?;
                let count = value
                    .as_i64()
                    .or_else(|| value.as_str().and_then(|s| s.parse::<i64>().ok()))
                    .ok_or_else(|| Error::Data("count".into()))?;
                Ok((crate::string(v, "id")?, count))
            })
            .collect()
    }
    pub fn depot(&self) -> Result<BTreeMap<String, i64>> {
        let names: BTreeMap<String, String> = serde_json::from_str(include_str!("items.json"))?;
        Ok(self
            .inventory()?
            .into_iter()
            .filter_map(|(id, count)| names.get(&id).map(|name| (name.clone(), count)))
            .collect())
    }
    pub fn operators(&self) -> Result<BTreeMap<String, OperatorInfo>> {
        array(&self.cultivate, "characters")?
            .iter()
            .map(|v| {
                Ok((
                    crate::string(v, "id")?,
                    OperatorInfo {
                        evolve: int(v, "evolvePhase")?,
                        mastery_levels: array(v, "skills")?
                            .iter()
                            .map(|v| int(v, "level"))
                            .collect::<Result<_>>()?,
                    },
                ))
            })
            .collect()
    }
    pub fn operator_names(&self) -> Result<BTreeMap<String, String>> {
        field(&self.player_info, "charInfoMap")?
            .as_object()
            .ok_or_else(|| Error::Data("charInfoMap".into()))?
            .values()
            .map(|v| Ok((crate::string(v, "id")?, crate::string(v, "name")?)))
            .collect()
    }
    pub fn sanity(&self, now: i64) -> Result<SanityStatus> {
        let v = &self.player_info["status"]["ap"];
        let mut current = int(v, "current")?;
        let total = int(v, "max")?;
        if current < total {
            current = (current + (now - int(v, "lastApAddTime")?).max(0) / 360).min(total);
        }
        Ok(SanityStatus {
            sanity: Capacity { current, total },
            full_at: int(v, "completeRecoveryTime")?,
        })
    }
    pub fn mission(&self) -> Result<MissionStatus> {
        let v = field(&self.player_info, "routine")?;
        Ok(MissionStatus {
            daily: decode(field(v, "daily")?)?,
            weekly: decode(field(v, "weekly")?)?,
        })
    }
    pub fn routine(&self, now: i64) -> Result<RoutineStatus> {
        let v = &self.player_info["tower"]["reward"];
        let mut sss_records = BTreeMap::new();
        if let Some(records) = self.player_info["tower"]["records"].as_array() {
            for rec in records {
                if let (Some(id), Some(best)) = (rec["towerId"].as_str(), rec["best"].as_i64()) {
                    sss_records.insert(id.to_owned(), best);
                }
            }
        }
        Ok(RoutineStatus {
            annihilation: decode(&self.player_info["campaign"]["reward"])?,
            annihilation_reset_at: annihilation_reset_at(now),
            sss_instrument: decode(field(v, "higherItem")?)?,
            sss_component: decode(field(v, "lowerItem")?)?,
            sss_reset_at: int(v, "termTs")?,
            sss_records,
        })
    }
    pub fn recruit(&self, now: i64) -> Result<RecruitOverview> {
        let recruits = array(&self.player_info, "recruit")?
            .iter()
            .map(|v| {
                let is_idle = int(v, "state")? != 2;
                Ok(RecruitStatus {
                    is_idle,
                    finish_at: if is_idle {
                        None
                    } else {
                        Some(int(v, "finishTs")?)
                    },
                })
            })
            .collect::<Result<_>>()?;
        let v = &self.player_info["building"]["hire"];
        let mut current = int(v, "refreshCount")?;
        let refresh_at = if current == 3 {
            None
        } else {
            Some(int(v, "completeWorkTime")?)
        };
        if refresh_at.is_some_and(|t| t < now) {
            current += 1;
        }
        Ok(RecruitOverview {
            recruits,
            refresh: Capacity { current, total: 3 },
            refresh_at,
        })
    }
    pub fn infrast(&self, now: i64) -> Result<InfrastOverview> {
        let b = field(&self.player_info, "building")?;
        let elapsed = (now - int(&self.player_info["status"], "storeTs")?).max(0);
        let v = field(b, "labor")?;
        let mut current = int(v, "value")?;
        let total = int(v, "maxValue")?;
        let mut remain = int(v, "remainSecs")?;
        if remain > 0 {
            current = (current
                + (elapsed as f64 * (total - current) as f64 / remain as f64) as i64)
                .min(total);
            remain -= elapsed;
        }
        let names = self.operator_names()?;
        let lookup = |id: &str, fix: bool| -> Result<String> {
            if fix {
                match id {
                    "char_1001_amiya2" => return Ok("阿米娅(近卫)".into()),
                    "char_1037_amiya3" => return Ok("阿米娅(医疗)".into()),
                    _ => {}
                }
            }
            names
                .get(id)
                .cloned()
                .ok_or_else(|| Error::Data(format!("operator name {id}")))
        };
        let exhausted_operators = array(b, "tiredChars")?
            .iter()
            .map(|v| lookup(&crate::string(v, "charId")?, false))
            .collect::<Result<_>>()?;
        let t = field(b, "training")?;
        let trainee = field(t, "trainee")?;
        let mastery = if trainee.is_null() || int(trainee, "targetSkill")? == -1 {
            None
        } else {
            let id = crate::string(trainee, "charId")?;
            let skill_id = usize::try_from(int(trainee, "targetSkill")?)
                .map_err(|_| Error::Data("targetSkill".into()))?;
            let operators = self.operators()?;
            let level = *operators
                .get(&id)
                .and_then(|o| o.mastery_levels.get(skill_id))
                .ok_or_else(|| Error::Data("trainee skill level".into()))?;
            let skill_mastery_level =
                usize::try_from(level).map_err(|_| Error::Data("mastery level".into()))?;
            let total = *[30000, 60000, 90000]
                .get(skill_mastery_level)
                .ok_or_else(|| Error::Data("mastery level".into()))?;
            let speed = float(t, "speed")?;
            let current = (total as f64 - float(t, "remainPoint")?
                + (30000.0 / 28800.0) * speed * elapsed as f64) as i64;
            let trainer = field(t, "trainer")?;
            Some(Mastery {
                trainee_name: lookup(&id, true)?,
                skill_id,
                skill_mastery_level,
                trainer_name: if trainer.is_null() {
                    None
                } else {
                    Some(lookup(&crate::string(trainer, "charId")?, false)?)
                },
                speed,
                progress: Progress {
                    current: current.min(total),
                    total,
                },
                remain_seconds: int(t, "remainSecs")?,
            })
        };
        Ok(InfrastOverview {
            drones: Capacity { current, total },
            drones_full_in: remain,
            exhausted_operators,
            mastery,
        })
    }
    pub fn overview(&self, now: i64) -> Result<AccountOverview> {
        Ok(AccountOverview {
            sanity: self.sanity(now)?,
            mission: self.mission()?,
            routine: self.routine(now)?,
            recruit: self.recruit(now)?,
            infrast: self.infrast(now)?,
        })
    }
}
