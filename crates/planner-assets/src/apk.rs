//! Seekable pinned HTTP ranges; metadata never falls back to a full APK download.
use crate::{Result, invalid};
use planner_runtime::apk::RangeReader;
use planner_runtime::cancellation::Cancellation;
use planner_runtime::http::{Client, Request};
use std::{io::Read, time::Duration};
pub struct Source<'a> {
    archive: zip::ZipArchive<RangeReader<'a>>,
    validator: Option<String>,
    version: String,
    url: String,
}
impl<'a> Source<'a> {
    pub fn open(
        client: &'a dyn Client,
        version: &str,
        budget: u64,
        timeout: Duration,
        cancel: &'a Cancellation,
    ) -> Result<Self> {
        let mut request = Request::get("https://ak.hypergryph.com/downloads/android_lastest", 0);
        request.headers_only = true;
        let response = client.send(&request)?;
        planner_runtime::apk::validate_url(&response.url, "ak.hycdn.cn")?;
        if response.status != 200 {
            return Err(invalid("APK redirect status"));
        }
        let url = response.url;
        let mut reader = RangeReader::open(client, &url, "ak.hycdn.cn", cancel)?;
        let info = planner_runtime::apk::read_apk_from(&mut reader)?;
        if info.package != "com.hypergryph.arknights" || info.version_name != version {
            return Err(invalid("APK identity differs from pinned resource client"));
        }
        reader.allow_selected_members(budget, 16384, timeout)?;
        let validator = reader.source_validator().map(str::to_owned);
        Ok(Self {
            archive: crate::safe::archive(reader)?,
            validator,
            version: version.into(),
            url,
        })
    }
    pub fn member(&mut self, name: &str, remaining: u64) -> Result<Vec<u8>> {
        let path = format!("assets/AB/Android/{name}");
        let mut entry = self.archive.by_name(&path)?;
        if entry.size() == 0
            || entry.size() > remaining
            || entry.compressed_size() > remaining
            || entry
                .unix_mode()
                .is_some_and(|m| !matches!(m & 0o170000, 0 | 0o100000))
        {
            return Err(invalid("APK member budget/type"));
        }
        let size = entry.size();
        let mut bytes = vec![];
        entry.by_ref().take(size + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 != size {
            return Err(invalid("APK member size"));
        }
        Ok(bytes)
    }
    pub fn identity(&self) -> serde_json::Value {
        serde_json::json!({"client_version":self.version,"url":self.url,"validator":self.validator})
    }
}
