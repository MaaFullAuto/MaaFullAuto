//! Explicit bounded official news collection. News never establishes game eligibility.
use crate::cancellation::Cancellation;
use crate::{
    Error, Result,
    http::{Client, Request, same_origin},
};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
};
pub const ORIGIN: &str = "https://ak.hypergryph.com";
pub const MAX_RESPONSE: u64 = 2 * 1024 * 1024;
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Budget {
    pub max_pages: u32,
    pub max_articles: usize,
    pub failure_backoff: u32,
}
impl Budget {
    pub fn validate(&self) -> Result<()> {
        if !(1..=100).contains(&self.max_pages)
            || !(1..=1000).contains(&self.max_articles)
            || !(1..=86400).contains(&self.failure_backoff)
        {
            return Err(Error::Invalid(
                "news requires explicit bounded pages/articles/failure_backoff".into(),
            ));
        }
        Ok(())
    }
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Article {
    pub cid: String,
    pub title: String,
    pub data: String,
    #[serde(rename = "displayTime")]
    pub display_time: i64,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}
pub fn parse_article(bytes: &[u8], id: &str) -> Result<Article> {
    let html =
        std::str::from_utf8(bytes).map_err(|_| Error::Invalid("news HTML is not UTF8".into()))?;
    let document = scraper::Html::parse_document(html);
    let selector = scraper::Selector::parse("script")
        .map_err(|_| Error::Invalid("invalid script selector".into()))?;
    let mut flight = String::new();
    for element in document.select(&selector) {
        let script = element.text().collect::<String>();
        let trimmed = script.trim().trim_end_matches(';');
        if let Some(payload) = trimmed
            .strip_prefix("self.__next_f.push(")
            .and_then(|s| s.strip_suffix(')'))
            && let Ok(Value::Array(values)) = serde_json::from_str::<Value>(payload)
            && values.first().and_then(Value::as_i64) == Some(1)
            && let Some(text) = values.get(1).and_then(Value::as_str)
        {
            flight.push_str(text);
        }
    }
    let mut articles = Vec::new();
    let mut remaining = flight.as_str();
    while let Some(pos) = remaining.find("\"articleData\"") {
        remaining = &remaining[pos + 13..];
        let Some(value) = remaining.trim_start().strip_prefix(':') else {
            continue;
        };
        let mut de = serde_json::Deserializer::from_str(value.trim_start());
        if let Ok(article) = Article::deserialize(&mut de)
            && article.cid == id
            && !articles.contains(&article)
        {
            articles.push(article);
        }
    }
    if articles.len() != 1 {
        return Err(Error::Invalid("official article structure changed or article id mismatched; HTML shell is not content".into()));
    }
    let article = articles.pop().unwrap();
    if article.title.trim().is_empty() || article.data.trim().is_empty() {
        return Err(Error::Invalid(
            "official article lacks title or body".into(),
        ));
    }
    Ok(article)
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct State {
    documents: BTreeMap<String, Document>,
    articles: BTreeMap<String, Record>,
    retry_at: i64,
    last_error: Option<String>,
    last_scan_at: Option<i64>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    sha256: String,
    fetched_at: i64,
    checked_at: i64,
    etag: Option<String>,
    modified: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Revision {
    pub sha256: String,
    pub first_fetched_at: i64,
    pub source_sha256: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    pub first_discovered_at: i64,
    pub revisions: Vec<Revision>,
    pub listing: Value,
    pub checked_at: Option<i64>,
    pub fetched_at: Option<i64>,
    pub published_at: Option<i64>,
    pub title: Option<String>,
    pub current_revision: Option<String>,
    pub source_sha256: Option<String>,
}
impl Record {
    fn discovered(now: i64, row: Value) -> Self {
        Self {
            first_discovered_at: now,
            revisions: Vec::new(),
            listing: row,
            checked_at: None,
            fetched_at: None,
            published_at: None,
            title: None,
            current_revision: None,
            source_sha256: None,
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Report {
    pub source: String,
    pub pagination_complete: bool,
    pub scan_complete: bool,
    pub pages_checked: u32,
    pub articles_checked: usize,
    pub pending_ids: Vec<String>,
    pub discovered_ids: Vec<String>,
    pub changed_ids: Vec<String>,
    pub index: PathBuf,
    pub articles: BTreeMap<String, Record>,
}
fn digest(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}
fn valid_hash(hash: &str) -> bool {
    hash.len() == 64
        && hash
            .bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}
fn atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| Error::Invalid("news path has no parent".into()))?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    if path.exists() {
        crate::cache::reject_reparse(path)?;
    }
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|e| Error::Io(e.error))?;
    Ok(())
}
fn persist(path: &Path, state: &State) -> Result<()> {
    atomic(path, &serde_json::to_vec(state)?)
}
fn save_blob(path: &Path, bytes: &[u8]) -> Result<()> {
    if path.exists() {
        crate::cache::reject_reparse(path)?;
        if fs::read(path)? != bytes {
            return Err(Error::Invalid("immutable news evidence is corrupt".into()));
        }
        Ok(())
    } else {
        atomic(path, bytes)
    }
}
fn check(cancel: &Cancellation) -> Result<()> {
    if cancel.is_cancelled() {
        Err(Error::Cancelled)
    } else {
        Ok(())
    }
}
fn document(
    state: &mut State,
    root: &Path,
    url: &str,
    http: &dyn Client,
    cancel: &Cancellation,
    clock: &dyn Fn() -> i64,
) -> Result<(Vec<u8>, Document)> {
    check(cancel)?;
    let old = state.documents.get(url);
    let mut request = Request::get(url, MAX_RESPONSE);
    if let Some(old) = old {
        if let Some(etag) = &old.etag {
            request.headers.insert("If-None-Match".into(), etag.clone());
        }
        if let Some(modified) = &old.modified {
            request
                .headers
                .insert("If-Modified-Since".into(), modified.clone());
        }
    }
    let response = http.send(&request)?;
    check(cancel)?;
    if !same_origin(&response.url, ORIGIN)? {
        return Err(Error::Invalid("news redirect left official origin".into()));
    }
    let (bytes, metadata) = match response.status {
        304 => {
            let old =
                old.ok_or_else(|| Error::Invalid("news 304 without source snapshot".into()))?;
            if !valid_hash(&old.sha256) {
                return Err(Error::Invalid("invalid news cache hash".into()));
            }
            let path = root.join("responses").join(format!("{}.bin", old.sha256));
            crate::cache::reject_reparse(&path)?;
            let bytes = fs::read(path)?;
            if digest(&bytes) != old.sha256 {
                return Err(Error::Invalid(
                    "official news cache checksum mismatch".into(),
                ));
            }
            let mut metadata = old.clone();
            metadata.checked_at = clock();
            (bytes, metadata)
        }
        200 => {
            if response.body.len() as u64 > MAX_RESPONSE {
                return Err(Error::Invalid("news response exceeds budget".into()));
            }
            let hash = digest(&response.body);
            let path = root.join("responses").join(format!("{hash}.bin"));
            save_blob(&path, &response.body)?;
            let metadata = Document {
                sha256: hash,
                fetched_at: clock(),
                checked_at: clock(),
                etag: response.header("etag").map(str::to_owned),
                modified: response.header("last-modified").map(str::to_owned),
            };
            (response.body, metadata)
        }
        status => {
            return Err(Error::HttpStatus {
                status,
                retry_after: response.header("retry-after").map(str::to_owned),
            });
        }
    };
    state.documents.insert(url.into(), metadata.clone());
    Ok((bytes, metadata))
}
/// Explicit call only. One lock serializes conditional snapshots, partial discovery and failure backoff.
pub fn collect(
    cache: &Path,
    budget: &Budget,
    cancel: &Cancellation,
    http: &dyn Client,
    clock: &dyn Fn() -> i64,
) -> Result<Report> {
    budget.validate()?;
    let root = cache.join("official-news");
    fs::create_dir_all(&root)?;
    crate::cache::reject_reparse(&root)?;
    let lock_path = root.join(".collect.lock");
    if lock_path.exists() {
        crate::cache::reject_reparse(&lock_path)?;
    }
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(lock_path)?;
    lock.lock_exclusive()?;
    let index = root.join("index.json");
    if index.exists() {
        crate::cache::reject_reparse(&index)?;
    }
    let mut state: State = if index.exists() {
        serde_json::from_slice(&fs::read(&index)?)?
    } else {
        State::default()
    };
    if clock() < state.retry_at {
        return Err(Error::Runtime(format!(
            "official news failure backoff until {}",
            state.retry_at
        )));
    }
    for name in ["responses", "revisions"] {
        fs::create_dir_all(root.join(name))?;
        crate::cache::reject_reparse(&root.join(name))?;
    }
    let result = (|| {
        let mut seen = Vec::new();
        let mut discovered = Vec::new();
        let mut fingerprints = BTreeSet::new();
        let mut pagination_complete = false;
        let mut pages_checked = 0;
        for page in 1..=budget.max_pages {
            let (content, _) = document(
                &mut state,
                &root,
                &format!("{ORIGIN}/api/news?page={page}"),
                http,
                cancel,
                clock,
            )?;
            let value: Value = serde_json::from_slice(&content)?;
            let data = value
                .get("data")
                .ok_or_else(|| Error::Invalid("official news pagination format changed".into()))?;
            let rows = data
                .get("list")
                .and_then(Value::as_array)
                .ok_or_else(|| Error::Invalid("official news page has no list".into()))?;
            let end = data
                .get("end")
                .and_then(Value::as_bool)
                .ok_or_else(|| Error::Invalid("official news end flag is invalid".into()))?;
            if value.get("code").and_then(Value::as_i64) != Some(0) {
                return Err(Error::Invalid("official news pagination failed".into()));
            }
            let mut ids = Vec::new();
            for row in rows {
                let id = row
                    .get("cid")
                    .and_then(Value::as_str)
                    .filter(|s| {
                        !s.is_empty() && s.len() <= 32 && s.bytes().all(|c| c.is_ascii_digit())
                    })
                    .ok_or_else(|| Error::Invalid("invalid official news id".into()))?
                    .to_owned();
                ids.push(id.clone());
                if !seen.contains(&id) {
                    seen.push(id.clone());
                }
                if !state.articles.contains_key(&id) {
                    state
                        .articles
                        .insert(id.clone(), Record::discovered(clock(), row.clone()));
                    discovered.push(id.clone());
                }
                state.articles.get_mut(&id).unwrap().listing = row.clone();
            }
            if !fingerprints.insert(ids) && !end {
                return Err(Error::Invalid(
                    "official news repeated a nonterminal page".into(),
                ));
            }
            pages_checked = page;
            if end {
                pagination_complete = true;
                break;
            }
        }
        let mut pending = seen;
        for id in state.articles.keys() {
            if !pending.contains(id) {
                pending.push(id.clone());
            }
        }
        pending.sort_by_key(|id| state.articles[id].checked_at.unwrap_or(0));
        let mut checked = Vec::new();
        let mut changed = Vec::new();
        for id in pending.iter().take(budget.max_articles) {
            let (bytes, metadata) = document(
                &mut state,
                &root,
                &format!("{ORIGIN}/news/{id}"),
                http,
                cancel,
                clock,
            )?;
            let article = parse_article(&bytes, id)?;
            let encoded = serde_json::to_vec(&article)?;
            let hash = digest(&encoded);
            let path = root.join("revisions").join(format!("{hash}.json"));
            save_blob(&path, &encoded)?;
            let record = state.articles.get_mut(id).unwrap();
            if record.revisions.last().is_none_or(|r| r.sha256 != hash) {
                record.revisions.push(Revision {
                    sha256: hash.clone(),
                    first_fetched_at: clock(),
                    source_sha256: metadata.sha256.clone(),
                });
                changed.push(id.clone());
            }
            record.current_revision = Some(hash);
            record.title = Some(article.title);
            record.published_at = Some(article.display_time);
            record.checked_at = Some(metadata.checked_at);
            record.fetched_at = Some(metadata.fetched_at);
            record.source_sha256 = Some(metadata.sha256);
            checked.push(id.clone());
        }
        state.last_scan_at = Some(clock());
        state.retry_at = 0;
        state.last_error = None;
        Ok(Report {
            source: ORIGIN.into(),
            pagination_complete,
            scan_complete: pagination_complete && checked.len() == pending.len(),
            pages_checked,
            articles_checked: checked.len(),
            pending_ids: pending[checked.len()..].to_vec(),
            discovered_ids: discovered,
            changed_ids: changed,
            index: index.clone(),
            articles: checked
                .into_iter()
                .map(|id| {
                    let record = state.articles[&id].clone();
                    (id, record)
                })
                .collect(),
        })
    })();
    if let Err(error) = &result
        && !matches!(error, Error::Cancelled)
    {
        let mut retry = clock().saturating_add(budget.failure_backoff as i64);
        if let Error::HttpStatus {
            retry_after: Some(after),
            ..
        } = error
        {
            let server = after
                .parse::<i64>()
                .ok()
                .filter(|s| *s >= 0)
                .map(|s| clock().saturating_add(s))
                .or_else(|| {
                    chrono::DateTime::parse_from_rfc2822(after)
                        .ok()
                        .map(|d| d.timestamp())
                });
            if let Some(server) = server {
                retry = retry.max(server);
            }
        }
        state.retry_at = retry;
        state.last_error = Some(error.to_string());
    }
    persist(&index, &state)?;
    result
}
