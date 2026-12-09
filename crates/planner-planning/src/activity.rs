use crate::{Result, array, invalid, number, object, text};
use chrono::{DateTime, FixedOffset, NaiveDateTime, TimeZone};
use serde::{Deserialize, Serialize};
use serde_json::Value;
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivityStatus {
    Upcoming,
    Active,
    Ended,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivityWindow {
    pub starts_at: i64,
    pub ends_at: i64,
    pub timezone_offset: i32,
}
impl ActivityWindow {
    pub fn status(&self, now: i64) -> ActivityStatus {
        if now < self.starts_at {
            ActivityStatus::Upcoming
        } else if now >= self.ends_at {
            ActivityStatus::Ended
        } else {
            ActivityStatus::Active
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecommendedStage {
    pub display: String,
    pub value: String,
    pub drop: String,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SideStory {
    pub key: String,
    pub name: String,
    pub tip: String,
    #[serde(flatten)]
    pub window: ActivityWindow,
    pub stages: Vec<RecommendedStage>,
    pub minimum_required: Option<String>,
}
pub fn is_ss_reopen(key: &str) -> bool {
    key.eq_ignore_ascii_case("SSReopen")
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceCollection {
    #[serde(flatten)]
    pub window: ActivityWindow,
    pub tip: String,
    pub is_resource_collection: bool,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MiniGame {
    #[serde(flatten)]
    pub window: ActivityWindow,
    pub display: String,
    pub value: String,
    pub tip: Option<String>,
    pub minimum_required: Option<String>,
    pub display_key: Option<String>,
    pub tip_key: Option<String>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivityData {
    pub side_stories: Vec<SideStory>,
    pub resource_collection: Option<ResourceCollection>,
    pub mini_games: Vec<MiniGame>,
}
impl ActivityData {
    pub fn active_side_stories(&self, now: i64) -> impl Iterator<Item = &SideStory> {
        self.side_stories
            .iter()
            .filter(move |s| s.window.status(now) == ActivityStatus::Active)
    }
}
fn optional(v: &Value, k: &str) -> Result<Option<String>> {
    v.get(k).map(|_| text(v, k)).transpose()
}
fn window(v: &Value) -> Result<ActivityWindow> {
    let offset = number(v, "TimeZone")?;
    if !(-23..=23).contains(&offset) {
        return Err(invalid("activity TimeZone"));
    }
    let zone =
        FixedOffset::east_opt(offset as i32 * 3600).ok_or_else(|| invalid("activity TimeZone"))?;
    let parse = |k| -> Result<i64> {
        let date = NaiveDateTime::parse_from_str(&text(v, k)?, "%Y/%m/%d %H:%M:%S")
            .map_err(|_| invalid("activity timestamp"))?;
        Ok(zone
            .from_local_datetime(&date)
            .single()
            .ok_or_else(|| invalid("activity timestamp"))?
            .timestamp())
    };
    let starts_at = parse("UtcStartTime")?;
    let ends_at = parse("UtcExpireTime")?;
    if starts_at >= ends_at {
        return Err(invalid("activity starts after end"));
    }
    Ok(ActivityWindow {
        starts_at,
        ends_at,
        timezone_offset: offset as i32,
    })
}
/// Parse required public sections, retaining source order and raw Drop text.
pub fn parse_activity_data(v: &Value) -> Result<ActivityData> {
    let official = v
        .get("Official")
        .ok_or_else(|| invalid("Official section"))?;
    let stories = official
        .get("sideStoryStage")
        .ok_or_else(|| invalid("sideStoryStage"))?;
    let mut side_stories = Vec::new();
    for (key, v) in object(stories)? {
        let a = v.get("Activity").ok_or_else(|| invalid("Activity"))?;
        side_stories.push(SideStory {
            key: key.clone(),
            name: text(a, "StageName")?,
            tip: text(a, "Tip")?,
            window: window(a)?,
            stages: array(v, "Stages")?
                .iter()
                .map(|v| {
                    Ok(RecommendedStage {
                        display: text(v, "Display")?,
                        value: text(v, "Value")?,
                        drop: text(v, "Drop")?,
                    })
                })
                .collect::<Result<_>>()?,
            minimum_required: optional(v, "MinimumRequired")?,
        });
    }
    let resource = official
        .get("resourceCollection")
        .ok_or_else(|| invalid("resourceCollection"))?;
    let resource_collection = if resource.is_null() {
        None
    } else {
        Some(ResourceCollection {
            window: window(resource)?,
            tip: text(resource, "Tip")?,
            is_resource_collection: resource
                .get("IsResourceCollection")
                .and_then(Value::as_bool)
                .ok_or_else(|| invalid("IsResourceCollection"))?,
        })
    };
    let mini_games = array(official, "miniGame")?
        .iter()
        .map(|v| {
            Ok(MiniGame {
                window: window(v)?,
                display: text(v, "Display")?,
                value: text(v, "Value")?,
                tip: optional(v, "Tip")?,
                minimum_required: optional(v, "MinimumRequired")?,
                display_key: optional(v, "DisplayKey")?,
                tip_key: optional(v, "TipKey")?,
            })
        })
        .collect::<Result<_>>()?;
    Ok(ActivityData {
        side_stories,
        resource_collection,
        mini_games,
    })
}
pub fn local_time(now: i64) -> Result<DateTime<FixedOffset>> {
    DateTime::from_timestamp(now, 0)
        .map(|d| d.with_timezone(&FixedOffset::east_opt(8 * 3600).unwrap()))
        .ok_or_else(|| invalid("timestamp out of range"))
}
#[derive(Clone, Copy, Debug, Serialize)]
#[serde(tag = "kind", content = "activity", rename_all = "snake_case")]
pub enum ActivityRef<'a> {
    SideStory(&'a SideStory),
    ResourceCollection(&'a ResourceCollection),
    MiniGame(&'a MiniGame),
}
impl ActivityData {
    pub fn by_status(&self, status: ActivityStatus, now: i64) -> Vec<ActivityRef<'_>> {
        let mut output = vec![];
        for story in &self.side_stories {
            if story.window.status(now) == status {
                output.push(ActivityRef::SideStory(story));
            }
        }
        if let Some(resource) = &self.resource_collection
            && resource.window.status(now) == status
        {
            output.push(ActivityRef::ResourceCollection(resource));
        }
        for game in &self.mini_games {
            if game.window.status(now) == status {
                output.push(ActivityRef::MiniGame(game));
            }
        }
        output
    }
    pub fn active(&self, now: i64) -> Vec<ActivityRef<'_>> {
        self.by_status(ActivityStatus::Active, now)
    }
    pub fn upcoming(&self, now: i64) -> Vec<ActivityRef<'_>> {
        self.by_status(ActivityStatus::Upcoming, now)
    }
    pub fn ended(&self, now: i64) -> Vec<ActivityRef<'_>> {
        self.by_status(ActivityStatus::Ended, now)
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ActivitySnapshot {
    pub data: ActivityData,
    pub source_url: String,
    pub fetched_at: i64,
    pub expires_at: i64,
    pub checked_at: i64,
    pub stale: bool,
    pub refresh_error: Option<String>,
}
impl ActivitySnapshot {
    pub fn is_stale(&self, now: i64) -> bool {
        self.stale || now >= self.expires_at
    }
}
pub fn validate_active_recommendations(data: &ActivityData, now: i64) -> Result<()> {
    for story in data.active_side_stories(now) {
        if story
            .stages
            .iter()
            .any(|s| s.value.is_empty() || s.drop.is_empty())
            || !story
                .stages
                .iter()
                .any(|s| !s.drop.is_empty() && s.drop.bytes().all(|b| b.is_ascii_digit()))
        {
            return Err(invalid(format!(
                "{}: incomplete active activity recommendations",
                story.key
            )));
        }
        for stage in &story.stages {
            if stage.drop.starts_with("搓玉效率") && !crate::farming::valid_efficiency(&stage.drop)
            {
                return Err(invalid(format!(
                    "{}: invalid efficiency recommendation",
                    story.key
                )));
            }
        }
    }
    Ok(())
}
