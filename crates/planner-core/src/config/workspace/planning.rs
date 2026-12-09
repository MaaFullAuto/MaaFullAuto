//! Account schemes describe work. Each timetable entry owns its bindings, clock and device.
use super::*;

pub(super) fn valid_planning_id(id: &str) -> bool {
    id == id.trim() && safe_filename_stem(id)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scheme {
    pub id: String,
    pub tasks: Vec<Business>,
    #[serde(flatten)]
    pub policy: Policy,
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Planning {
    pub queues: Vec<QueueTemplate>,
    pub schedules: Vec<TimetableEntry>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QueueTemplate {
    pub id: String,
    #[serde(default)]
    pub accounts: Vec<String>,
    #[serde(default = "two")]
    pub rounds: u8,
}
pub fn two() -> u8 {
    2
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimetableEntry {
    pub id: String,
    pub emulator: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue: Option<String>,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub times: Vec<String>,
    #[serde(default = "weekdays")]
    pub weekdays: Vec<u8>,
    #[serde(default)]
    pub members: Vec<Assignment>,
}
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Assignment {
    pub account: String,
    pub scheme: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimetableBinding {
    pub id: String,
    pub emulator: String,
    pub scheme: String,
}

/// Resolved runtime route for one batch, retained independently of future configuration edits.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Route {
    pub emulator: String,
    pub queue: Option<String>,
    pub rounds: u8,
}

impl TimetableEntry {
    pub fn batch(&self, template: Option<&QueueTemplate>) -> Queue {
        let mut members: Vec<_> = self
            .members
            .iter()
            .map(|m| QueueMember {
                profile: m.account.clone(),
                schedule: m.scheme.clone(),
            })
            .collect();
        if let Some(q) = template {
            members.sort_by_key(|m| q.accounts.iter().position(|a| a == &m.profile));
        }
        // A single exclusive entry uses the independent timer also exposed by daily.next.
        let standalone = self.queue.is_none() && members.len() == 1;
        Queue {
            id: self.id.clone(),
            enabled: self.enabled && !members.is_empty() && !standalone,
            members,
            times: self.times.clone(),
            weekdays: self.weekdays.clone(),
            route: Route {
                emulator: self.emulator.clone(),
                queue: self.queue.clone(),
                rounds: template.map_or(1, |q| q.rounds),
            },
        }
    }
}

impl Planning {
    pub fn append_members(&mut self) {
        for entry in &self.schedules {
            if let Some(queue) = self
                .queues
                .iter_mut()
                .find(|q| Some(&q.id) == entry.queue.as_ref())
            {
                for member in &entry.members {
                    if !queue.accounts.contains(&member.account) {
                        queue.accounts.push(member.account.clone());
                    }
                }
            }
        }
    }

    pub fn edit_account(&mut self, old: &str, new: Option<&str>) {
        for q in &mut self.queues {
            q.accounts
                .retain_mut(|name| replace_account(name, old, new));
        }
        for s in &mut self.schedules {
            s.members
                .retain_mut(|m| replace_account(&mut m.account, old, new));
        }
    }

    pub(super) fn compile(&self, config: &mut Config) -> Result<()> {
        let profiles: BTreeSet<_> = config.profiles.iter().map(|p| p.name.as_str()).collect();
        let mut ids = BTreeSet::new();
        for queue in &self.queues {
            if !valid_planning_id(&queue.id)
                || !ids.insert(&queue.id)
                || !(1..=2).contains(&queue.rounds)
                || !unique(&queue.accounts)
                || queue
                    .accounts
                    .iter()
                    .any(|a| !profiles.contains(a.as_str()))
            {
                return Err(invalid("invalid queue name, account order or round count"));
            }
        }
        ids.clear();
        // Resolve only against account-owned schemes, never against another compiled timetable entry.
        let schemes: BTreeMap<_, _> = config
            .schedules
            .iter()
            .enumerate()
            .map(|(i, s)| (s.id.clone(), i))
            .collect();
        for entry in &self.schedules {
            if !valid_planning_id(&entry.id)
                || !ids.insert(&entry.id)
                || entry.emulator.trim().is_empty()
                || !unique(&entry.members)
                || !unique(&entry.times)
                || !days(&entry.weekdays)
                || (entry.enabled && entry.times.is_empty())
            {
                return Err(invalid(
                    "invalid timetable name, emulator, timer or repeated assignment",
                ));
            }
            for time in &entry.times {
                parse_time(time)?;
            }
            let template = entry
                .queue
                .as_ref()
                .map(|id| {
                    self.queues
                        .iter()
                        .find(|q| q.id == *id)
                        .ok_or_else(|| invalid("schedule references an unknown queue"))
                })
                .transpose()?;
            if template.is_none()
                && entry
                    .members
                    .windows(2)
                    .any(|w| w[0].account != w[1].account)
            {
                return Err(invalid(
                    "an exclusive schedule can contain only one account",
                ));
            }
            for m in &entry.members {
                if !schemes.contains_key(&schedule_id(&m.account, &m.scheme)) {
                    return Err(invalid(format!(
                        "schedule {} references missing scheme {}/{}",
                        entry.id, m.account, m.scheme
                    )));
                }
            }
            // Retain the standalone timer and daily.next/skip/postpone semantics for single exclusive runs.
            if template.is_none()
                && let [m] = entry.members.as_slice()
            {
                let key = schedule_id(&m.account, &m.scheme);
                let index = schemes[&key];
                let mut execution = config.schedules[index].clone();
                execution.timetable = Some(TimetableBinding {
                    id: entry.id.clone(),
                    emulator: entry.emulator.clone(),
                    scheme: m.scheme.clone(),
                });
                execution.times.clone_from(&entry.times);
                execution.weekdays.clone_from(&entry.weekdays);
                execution.enabled = entry.enabled;
                execution.id = format!("calendar-{}", &revision(entry.id.as_bytes())[..32]);
                config.schedules.push(execution);
            }
            config.queues.push(entry.batch(template));
        }
        for p in &mut config.profiles {
            if p.emulator_name.is_none() {
                p.emulator_name = self
                    .schedules
                    .iter()
                    .find(|s| s.members.iter().any(|m| m.account == p.name))
                    .map(|s| s.emulator.clone());
            }
        }
        Ok(())
    }
}

fn replace_account(name: &mut String, old: &str, new: Option<&str>) -> bool {
    if name != old {
        return true;
    }
    if let Some(new) = new {
        *name = new.to_owned();
        return true;
    }
    false
}

impl Documents {
    pub fn planning(&self) -> Result<Planning> {
        let daemon: Daemon = toml::from_str(self.daemon.trim_start_matches('\u{feff}'))?;
        let mut planning = daemon.planning;
        planning.append_members();
        Ok(planning)
    }

    pub fn set_planning(&mut self, planning: &Planning) -> Result<()> {
        let mut daemon: toml::Table = toml::from_str(self.daemon.trim_start_matches('\u{feff}'))?;
        daemon.insert(
            "planning".into(),
            toml::Value::try_from(planning).map_err(|e| invalid(e.to_string()))?,
        );
        self.daemon = toml::to_string_pretty(&daemon).map_err(|e| invalid(e.to_string()))?;
        Ok(())
    }
}
