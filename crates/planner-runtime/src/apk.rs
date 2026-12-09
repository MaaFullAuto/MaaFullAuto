//! Bounded Android binary XML and local/remote APK metadata. No full APK download fallback.
use crate::cancellation::Cancellation;
use crate::{
    Error, Result,
    http::{Client, Request},
};
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::{BufReader, Read, Seek, SeekFrom, Write},
    ops::Range,
    path::Path,
    time::{Duration, Instant},
};
const TAIL_BYTES: u64 = 512 * 1024;
const MAX_RANGE: u64 = 1024 * 1024;
const CACHE_BYTES: usize = 2 * 1024 * 1024;
pub const MANIFEST_LIMIT: u64 = 8 * 1024 * 1024;
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApkInfo {
    pub package: String,
    pub version_code: u64,
    pub version_name: String,
}
fn invalid() -> Error {
    Error::Invalid("damaged Android binary manifest".into())
}
fn u16_at(data: &[u8], pos: usize) -> Result<u16> {
    Ok(u16::from_le_bytes(
        data.get(pos..pos + 2)
            .ok_or_else(invalid)?
            .try_into()
            .map_err(|_| invalid())?,
    ))
}
fn u32_at(data: &[u8], pos: usize) -> Result<u32> {
    Ok(u32::from_le_bytes(
        data.get(pos..pos + 4)
            .ok_or_else(invalid)?
            .try_into()
            .map_err(|_| invalid())?,
    ))
}
fn string(strings: &[String], index: u32) -> Result<&str> {
    strings
        .get(index as usize)
        .map(String::as_str)
        .ok_or_else(invalid)
}
fn length(data: &[u8], pos: &mut usize, utf8: bool) -> Result<usize> {
    if utf8 {
        let first = *data.get(*pos).ok_or_else(invalid)? as usize;
        *pos += 1;
        if first & 0x80 != 0 {
            let second = *data.get(*pos).ok_or_else(invalid)? as usize;
            *pos += 1;
            Ok(((first & 0x7f) << 8) | second)
        } else {
            Ok(first)
        }
    } else {
        let first = u16_at(data, *pos)? as usize;
        *pos += 2;
        if first & 0x8000 != 0 {
            let second = u16_at(data, *pos)? as usize;
            *pos += 2;
            Ok(((first & 0x7fff) << 16) | second)
        } else {
            Ok(first)
        }
    }
}
struct Attributes<'a> {
    chunk: &'a [u8],
    strings: &'a [String],
    first: usize,
    stride: usize,
    count: usize,
}
impl Attributes<'_> {
    fn get(&self, key: &str) -> Result<Option<String>> {
        let mut result = None;
        for index in 0..self.count {
            let pos = self.first + index * self.stride;
            if string(self.strings, u32_at(self.chunk, pos + 4)?)? != key {
                continue;
            }
            let raw = u32_at(self.chunk, pos + 8)?;
            let kind = self.chunk[pos + 15];
            let value = u32_at(self.chunk, pos + 16)?;
            let value = if raw != u32::MAX {
                string(self.strings, raw)?.to_owned()
            } else if kind == 3 {
                string(self.strings, value)?.to_owned()
            } else if [0x10, 0x11].contains(&kind) {
                value.to_string()
            } else {
                return Err(invalid());
            };
            if result.replace(value).is_some() {
                return Err(invalid());
            }
        }
        Ok(result)
    }
}
fn visit_manifest(
    data: &[u8],
    mut visit: impl FnMut(&str, &Attributes<'_>) -> Result<bool>,
) -> Result<()> {
    if data.len() as u64 > MANIFEST_LIMIT
        || u16_at(data, 0)? != 3
        || u32_at(data, 4)? as usize != data.len()
    {
        return Err(invalid());
    }
    let mut offset = u16_at(data, 2)? as usize;
    let mut strings = Vec::new();
    if offset < 8 {
        return Err(invalid());
    }
    while offset + 8 <= data.len() {
        let kind = u16_at(data, offset)?;
        let header = u16_at(data, offset + 2)? as usize;
        let size = u32_at(data, offset + 4)? as usize;
        if header < 8 || size < header || size > data.len() - offset {
            return Err(invalid());
        }
        let chunk = &data[offset..offset + size];
        if kind == 1 {
            let count = u32_at(chunk, 8)? as usize;
            let flags = u32_at(chunk, 16)?;
            let start = u32_at(chunk, 20)? as usize;
            let utf8 = flags & 0x100 != 0;
            if header < 28
                || count > (size - header) / 4
                || start < header + count * 4
                || start > size
            {
                return Err(invalid());
            }
            strings.clear();
            for index in 0..count {
                let relative = u32_at(chunk, header + index * 4)? as usize;
                let mut pos = start
                    .checked_add(relative)
                    .filter(|p| *p < size)
                    .ok_or_else(invalid)?;
                let chars = length(chunk, &mut pos, utf8)?;
                let count = if utf8 {
                    length(chunk, &mut pos, true)?
                } else {
                    chars.checked_mul(2).ok_or_else(invalid)?
                };
                let bytes = chunk
                    .get(pos..pos.checked_add(count).ok_or_else(invalid)?)
                    .ok_or_else(invalid)?;
                let value = if utf8 {
                    std::str::from_utf8(bytes)
                        .map_err(|_| invalid())?
                        .to_owned()
                } else {
                    let words: Vec<_> = bytes
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|b| u16::from_le_bytes(*b))
                        .collect();
                    String::from_utf16(&words).map_err(|_| invalid())?
                };
                let terminator = if utf8 { 1 } else { 2 };
                if chunk
                    .get(pos + count..pos + count + terminator)
                    .is_none_or(|v| v.iter().any(|b| *b != 0))
                {
                    return Err(invalid());
                }
                strings.push(value);
            }
        } else if kind == 0x102 {
            let tag = string(&strings, u32_at(chunk, 20)?)?;
            let first = 16 + u16_at(chunk, 24)? as usize;
            let stride = u16_at(chunk, 26)? as usize;
            let count = u16_at(chunk, 28)? as usize;
            if stride < 20 || first < 36 || first > size || count > (size - first) / stride {
                return Err(invalid());
            }
            if visit(
                tag,
                &Attributes {
                    chunk,
                    strings: &strings,
                    first,
                    stride,
                    count,
                },
            )? {
                return Ok(());
            }
        }
        offset += size;
    }
    if offset != data.len() {
        return Err(invalid());
    }
    Ok(())
}
pub fn read_manifest(data: &[u8]) -> Result<ApkInfo> {
    let mut result = None;
    visit_manifest(data, |tag, attrs| {
        if tag != "manifest" {
            return Ok(false);
        }
        let package = attrs
            .get("package")?
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(invalid)?;
        let version_name = attrs
            .get("versionName")?
            .filter(|s| !s.is_empty())
            .ok_or_else(invalid)?;
        let minor = attrs
            .get("versionCode")?
            .ok_or_else(invalid)?
            .parse::<u32>()
            .map_err(|_| invalid())?;
        let major = attrs
            .get("versionCodeMajor")?
            .map_or(Ok(0), |s| s.parse::<u32>())
            .map_err(|_| invalid())?;
        result = Some(ApkInfo {
            package,
            version_name,
            version_code: (major as u64) << 32 | minor as u64,
        });
        Ok(true)
    })?;
    result.ok_or_else(invalid)
}
pub(crate) fn launcher_version(data: &[u8]) -> Result<Option<String>> {
    let mut version = None;
    visit_manifest(data, |tag, attrs| {
        if tag == "meta-data" && attrs.get("name")?.as_deref() == Some("hgUpdateVersion") {
            let value = attrs.get("value")?.ok_or_else(invalid)?;
            if version.replace(value).is_some() {
                return Err(invalid());
            }
        }
        Ok(false)
    })?;
    Ok(version)
}
pub fn read_apk(path: &Path) -> Result<ApkInfo> {
    read_apk_from(File::open(path)?)
}
/// Read the binary manifest from a seekable APK.
pub fn read_apk_from(source: impl Read + Seek) -> Result<ApkInfo> {
    let mut zip = crate::snapshots::checked_zip(source)?;
    let mut entry = zip.by_name("AndroidManifest.xml")?;
    if entry.size() > MANIFEST_LIMIT || entry.compressed_size() > 1024 * 1024 {
        return Err(invalid());
    }
    let mut bytes = Vec::new();
    entry
        .by_ref()
        .take(MANIFEST_LIMIT + 1)
        .read_to_end(&mut bytes)?;
    read_manifest(&bytes)
}
pub fn validate_url(url: &str, allowed_host: &str) -> Result<()> {
    let url =
        reqwest::Url::parse(url).map_err(|_| Error::Invalid("invalid official APK URL".into()))?;
    if url.scheme() != "https"
        || url.host_str() != Some(allowed_host)
        || !url.path().ends_with(".apk")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some_and(|p| p != 443)
    {
        return Err(Error::Invalid("unexpected official APK URL".into()));
    }
    Ok(())
}
struct MemberBudget {
    bytes_left: u64,
    requests_left: u32,
}

struct DirectoryCache {
    range: Range<u64>,
    data: BufReader<tempfile::SpooledTempFile>,
    position: u64,
}

impl DirectoryCache {
    fn read_at(&mut self, position: u64, output: &mut [u8]) -> std::io::Result<usize> {
        if position != self.position {
            self.data
                .seek(SeekFrom::Start(position - self.range.start))?;
            self.position = position;
        }
        let len = (self.range.end - position).min(output.len() as u64) as usize;
        let n = self.data.read(&mut output[..len])?;
        self.position += n as u64;
        Ok(n)
    }
}

/// Seekable official APK view with a pinned suffix and central directory.
pub struct RangeReader<'a> {
    client: &'a dyn Client,
    url: String,
    cancel: &'a Cancellation,
    size: u64,
    position: u64,
    tail: Vec<u8>,
    directory: Option<DirectoryCache>,
    validator: Option<String>,
    blocks: Vec<(u64, Vec<u8>)>,
    deadline: Instant,
    member_budget: Option<MemberBudget>,
}
impl<'a> RangeReader<'a> {
    /// Open only an allowlisted HTTPS origin. No full-body fallback is available.
    pub fn open(
        client: &'a dyn Client,
        url: &str,
        allowed_host: &str,
        cancel: &'a Cancellation,
    ) -> Result<Self> {
        validate_url(url, allowed_host)?;
        Self::new(client, url, cancel)
    }
    /// Call only after validating the package and pinned clientVersion from the
    /// manifest. This grants selected ZIP members an explicit additional budget.
    pub fn allow_selected_members(
        &mut self,
        additional_bytes: u64,
        max_requests: u32,
        timeout: Duration,
    ) -> Result<()> {
        if self.member_budget.is_some()
            || additional_bytes == 0
            || additional_bytes > 1024 * 1024 * 1024
            || !(16..=16384).contains(&max_requests)
            || timeout.is_zero()
            || timeout > Duration::from_secs(3600)
            || self.validator.is_none()
        {
            return Err(Error::Invalid(
                "invalid selected APK member budget or missing validator".into(),
            ));
        }
        self.member_budget = Some(MemberBudget {
            bytes_left: additional_bytes,
            requests_left: max_requests,
        });
        self.deadline = Instant::now() + timeout;
        Ok(())
    }
    pub fn source_validator(&self) -> Option<&str> {
        self.validator.as_deref()
    }

    fn new(client: &'a dyn Client, url: &str, cancel: &'a Cancellation) -> Result<Self> {
        let mut reader = Self {
            client,
            url: url.into(),
            cancel,
            size: 0,
            position: 0,
            tail: Vec::new(),
            directory: None,
            validator: None,
            blocks: Vec::new(),
            deadline: Instant::now() + Duration::from_secs(30),
            member_budget: None,
        };
        reader.tail = reader.fetch(None, TAIL_BYTES)?;
        let tail_start = reader.size.saturating_sub(TAIL_BYTES);
        let directory = crate::snapshots::zip_directory(&mut reader)?;
        if directory.offset.checked_add(directory.size) != Some(directory.trailer_start) {
            return Err(Error::Invalid(
                "invalid APK central directory bounds".into(),
            ));
        }
        let missing_end = tail_start.min(directory.trailer_start);
        if directory.offset < missing_end {
            let range = directory.offset..missing_end;
            let mut data = tempfile::spooled_tempfile(CACHE_BYTES);
            let mut offset = range.start;
            while offset < range.end {
                let len = (range.end - offset).min(MAX_RANGE);
                data.write_all(&reader.fetch(Some(offset), len)?)?;
                offset += len;
            }
            data.rewind()?;
            reader.directory = Some(DirectoryCache {
                position: range.start,
                range,
                data: BufReader::new(data),
            });
        }
        reader.position = 0;
        Ok(reader)
    }
    // An absent offset requests the suffix before the APK length is known.
    fn fetch(&mut self, start: Option<u64>, len: u64) -> Result<Vec<u8>> {
        if self.cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(Error::Invalid("APK range deadline exceeded".into()));
        }
        if let Some(budget) = &mut self.member_budget {
            if len > budget.bytes_left || budget.requests_left == 0 {
                return Err(Error::Invalid("selected APK member budget exceeded".into()));
            }
            budget.requests_left -= 1;
        }
        let mut request = Request::get(&self.url, len);
        request.timeout = remaining.min(Duration::from_secs(20));
        request.required_status = Some(206);
        request.exact_url = true;
        request.identity_encoding = true;
        let range = match start {
            Some(start) => format!("bytes={start}-{}", start + (len - 1)),
            None => format!("bytes=-{len}"),
        };
        request.headers.insert("Range".into(), range);
        request
            .headers
            .insert("Accept-Encoding".into(), "identity".into());
        if let Some(validator) = &self.validator {
            request.headers.insert("If-Range".into(), validator.clone());
        } else if self.size != 0 {
            return Err(Error::Invalid(
                "missing validator for additional APK ranges".into(),
            ));
        }
        let response = self.client.send(&request)?;
        if response.status != 206
            || response.url != self.url
            || response
                .header("Content-Encoding")
                .is_some_and(|s| s != "identity")
        {
            return Err(Error::Invalid(
                "CDN does not provide consistent ranges; no full-download fallback".into(),
            ));
        }
        let range = response
            .header("Content-Range")
            .and_then(|s| s.strip_prefix("bytes "))
            .ok_or_else(|| Error::Invalid("missing Content-Range".into()))?;
        let (interval, total) = range.split_once('/').ok_or_else(invalid)?;
        let (begin, end) = interval.split_once('-').ok_or_else(invalid)?;
        let begin = begin.parse::<u64>().map_err(|_| invalid())?;
        let end = end.parse::<u64>().map_err(|_| invalid())?;
        let total = total.parse::<u64>().map_err(|_| invalid())?;
        let expected_start = start.unwrap_or_else(|| total.saturating_sub(len));
        if expected_start >= total
            || begin != expected_start
            || end != expected_start.saturating_add(len).min(total) - 1
            || (self.size != 0 && self.size != total)
            || response.body.len() as u64 != end - begin + 1
        {
            return Err(Error::Invalid(
                "APK Content-Range length changed or mismatched".into(),
            ));
        }
        let validator = response
            .header("ETag")
            .filter(|v| !v.starts_with("W/"))
            .or_else(|| response.header("Last-Modified"))
            .map(str::to_owned);
        if self.size != 0 && self.validator != validator {
            return Err(Error::Invalid("APK range validator changed".into()));
        }
        self.size = total;
        self.validator = validator;
        if let Some(budget) = &mut self.member_budget {
            budget.bytes_left -= response.body.len() as u64;
        }
        Ok(response.body)
    }
}
impl Read for RangeReader<'_> {
    fn read(&mut self, output: &mut [u8]) -> std::io::Result<usize> {
        let count = (output.len() as u64)
            .min(self.size.saturating_sub(self.position))
            .min(MAX_RANGE);
        if count == 0 {
            return Ok(0);
        }
        let tail_start = self.size - self.tail.len() as u64;
        if self.position >= tail_start {
            let start = (self.position - tail_start) as usize;
            output[..count as usize].copy_from_slice(&self.tail[start..start + count as usize]);
            self.position += count;
            return Ok(count as usize);
        }
        if let Some(directory) = &mut self.directory
            && directory.range.contains(&self.position)
        {
            let n = directory.read_at(self.position, &mut output[..count as usize])?;
            self.position += n as u64;
            return Ok(n);
        }
        let cached = self.blocks.iter().position(|(start, bytes)| {
            (*start..*start + bytes.len() as u64).contains(&self.position)
        });
        let index = if let Some(index) = cached {
            index
        } else {
            let next = self
                .blocks
                .iter()
                .map(|(start, _)| *start)
                .chain(
                    self.directory
                        .as_ref()
                        .map(|directory| directory.range.start),
                )
                .chain(std::iter::once(tail_start))
                .filter(|start| *start > self.position)
                .min()
                .unwrap_or(tail_start);
            let read_ahead = self
                .member_budget
                .as_ref()
                .map_or(128 * 1024, |budget| (16 * 1024).min(budget.bytes_left));
            let len = count.max(read_ahead).min(next - self.position);
            let bytes = self
                .fetch(Some(self.position), len)
                .map_err(std::io::Error::other)?;
            while self
                .blocks
                .iter()
                .map(|(_, block)| block.len())
                .sum::<usize>()
                + bytes.len()
                > CACHE_BYTES
            {
                self.blocks.remove(0);
            }
            self.blocks.push((self.position, bytes));
            self.blocks.len() - 1
        };
        let (start, bytes) = &self.blocks[index];
        let offset = (self.position - start) as usize;
        let n = (count as usize).min(bytes.len() - offset);
        output[..n].copy_from_slice(&bytes[offset..offset + n]);
        self.position += n as u64;
        Ok(n)
    }
}
impl Seek for RangeReader<'_> {
    fn seek(&mut self, from: SeekFrom) -> std::io::Result<u64> {
        let position = match from {
            SeekFrom::Start(n) => n as i128,
            SeekFrom::Current(n) => self.position as i128 + n as i128,
            SeekFrom::End(n) => self.size as i128 + n as i128,
        };
        if position < 0 || position > u64::MAX as i128 {
            return Err(std::io::Error::other("invalid APK range seek"));
        }
        self.position = position as u64;
        Ok(self.position)
    }
}
pub fn read_remote_apk(
    client: &dyn Client,
    url: &str,
    allowed_host: &str,
    cancel: &Cancellation,
) -> Result<ApkInfo> {
    read_apk_from(RangeReader::open(client, url, allowed_host, cancel)?)
}
