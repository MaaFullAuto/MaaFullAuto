//! Read only the Core members of the official Windows release ZIP.
use super::{core_member, safe_path, zip_directory};
use crate::{
    Error, Result,
    cancellation::Cancellation,
    http::{Client, Request, Response},
};
use std::{
    fs::OpenOptions,
    io::{Read, Seek, SeekFrom, Write},
    ops::Range,
    path::Path,
    time::{Duration, Instant},
};

fn invalid(message: &str) -> Error {
    Error::Invalid(message.into())
}

fn release_range(
    client: &dyn Client,
    url: &str,
    range: Range<u64>,
    total: u64,
    etag: Option<&str>,
) -> Result<Response> {
    let end = range.end - 1;
    let mut request = Request::get(url, range.end - range.start);
    request.required_status = Some(206);
    request.identity_encoding = true;
    request.exact_url = etag.is_some();
    request
        .headers
        .insert("Range".into(), format!("bytes={}-{end}", range.start));
    request
        .headers
        .insert("Accept-Encoding".into(), "identity".into());
    if let Some(etag) = etag {
        request.headers.insert("If-Range".into(), etag.to_owned());
    }
    let response = client.send(&request)?;
    let destination = reqwest::Url::parse(&response.url)
        .map_err(|_| invalid("invalid release asset redirect"))?;
    if destination.scheme() != "https"
        || !matches!(
            destination.host_str(),
            Some(
                "release-assets.githubusercontent.com"
                    | "objects.githubusercontent.com"
                    | "github.com"
            )
        )
        || response.status != 206
        || response.body.len() as u64 != request.max_body
        || response.header("Content-Range")
            != Some(format!("bytes {}-{end}/{total}", range.start).as_str())
        || etag.is_some_and(|etag| response.url != url || response.header("ETag") != Some(etag))
    {
        return Err(invalid(
            "official Core release returned an inconsistent ZIP range",
        ));
    }
    Ok(response)
}

fn spans(reader: &mut (impl Read + Seek)) -> Result<Vec<Range<u64>>> {
    let directory = zip_directory(reader)?;
    reader.seek(SeekFrom::Start(directory.offset))?;
    let mut offsets = Vec::new();
    let mut header = [0u8; 46];
    for _ in 0..directory.entries {
        reader.read_exact(&mut header)?;
        if &header[..4] != b"PK\x01\x02" {
            return Err(invalid("invalid Core ZIP directory member"));
        }
        let at = |i| u16::from_le_bytes([header[i], header[i + 1]]);
        let offset = u32::from_le_bytes(header[42..46].try_into().unwrap()) as u64;
        if offset >= directory.offset || at(34) != 0 {
            return Err(invalid("unsupported Core ZIP local offset"));
        }
        let mut name = vec![0; at(28) as usize];
        reader.read_exact(&mut name)?;
        let path = safe_path(
            std::str::from_utf8(&name).map_err(|_| invalid("Core ZIP filename is not UTF-8"))?,
        )?;
        reader.seek(SeekFrom::Current(i64::from(at(30)) + i64::from(at(32))))?;
        offsets.push((offset, core_member(&path)));
    }
    if reader.stream_position()? != directory.offset + directory.size {
        return Err(invalid("Core ZIP directory size differs"));
    }
    offsets.sort_unstable();
    offsets.push((directory.offset, false));
    let mut selected: Vec<Range<u64>> = Vec::new();
    for window in offsets.windows(2) {
        let (start, keep) = window[0];
        let end = window[1].0;
        if start >= end {
            return Err(invalid("duplicate Core ZIP local offset"));
        }
        if keep {
            if let Some(last) = selected.last_mut().filter(|last| last.end == start) {
                last.end = end;
            } else {
                selected.push(start..end);
            }
        }
    }
    Ok(selected)
}

pub fn selected_core_archive(
    client: &dyn Client,
    url: &str,
    total: u64,
    destination: &Path,
    cancel: &Cancellation,
) -> Result<()> {
    if !url.starts_with(
        "https://github.com/MaaAssistantArknights/MaaAssistantArknights/releases/download/",
    ) || total == 0
        || total > 2 * 1024 * 1024 * 1024
        || cancel.is_cancelled()
    {
        return Err(invalid("invalid official Core release range request"));
    }
    let tail = total.saturating_sub(128 * 1024);
    let first = release_range(client, url, tail..total, total, None)?;
    let etag = first
        .header("ETag")
        .filter(|v| v.starts_with('"') && v.ends_with('"'))
        .ok_or_else(|| invalid("Core release range lacks a strong ETag"))?;
    let mut output = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(destination)?;
    output.seek(SeekFrom::Start(tail))?;
    output.write_all(&first.body)?;
    let deadline = Instant::now() + Duration::from_secs(300);
    let copy = |output: &mut std::fs::File, range: Range<u64>| -> Result<()> {
        let mut cursor = range.start;
        while cursor < range.end {
            if cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            if Instant::now() >= deadline {
                return Err(invalid("Core release range deadline exceeded"));
            }
            let end = (cursor + 8 * 1024 * 1024).min(range.end);
            let chunk = release_range(client, &first.url, cursor..end, total, Some(etag))?;
            output.seek(SeekFrom::Start(cursor))?;
            output.write_all(&chunk.body)?;
            cursor = end;
        }
        Ok(())
    };
    let directory = zip_directory(&mut output)?;
    if directory.offset < tail {
        copy(&mut output, directory.offset..tail)?;
    }
    for span in spans(&mut output)? {
        if span.start < tail {
            copy(&mut output, span.start..span.end.min(tail))?;
        }
    }
    output.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::BTreeMap, io::Cursor, sync::Mutex};

    struct Release {
        zip: Vec<u8>,
        requested: Mutex<Vec<Range<u64>>>,
    }

    impl Client for Release {
        fn send(&self, request: &Request) -> Result<Response> {
            let (begin, end) = request.headers["Range"]
                .strip_prefix("bytes=")
                .unwrap()
                .split_once('-')
                .unwrap();
            let start: u64 = begin.parse().unwrap();
            let end: u64 = end.parse::<u64>().unwrap() + 1;
            let mut requests = self.requested.lock().unwrap();
            if !requests.is_empty() {
                assert_eq!(request.headers["If-Range"], "\"release\"");
            }
            requests.push(start..end);
            Ok(Response {
                status: 206,
                url: "https://release-assets.githubusercontent.com/fixture".into(),
                headers: BTreeMap::from([
                    ("ETag".into(), "\"release\"".into()),
                    (
                        "Content-Range".into(),
                        format!("bytes {start}-{}/{}", end - 1, self.zip.len()),
                    ),
                ]),
                body: self.zip[start as usize..end as usize].to_vec(),
            })
        }
    }

    #[test]
    fn downloads_core_members_without_requesting_gui_member_bytes() {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let option = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        for (name, data) in [
            ("MaaCore.dll", vec![1; 512]),
            ("MAA.exe", vec![2; 64 * 1024]),
            ("resource/version.json", vec![3; 200 * 1024]),
        ] {
            writer.start_file(name, option).unwrap();
            writer.write_all(&data).unwrap();
        }
        let zip = writer.finish().unwrap().into_inner();
        let (begin, end) = {
            let mut parsed = zip::ZipArchive::new(Cursor::new(&zip)).unwrap();
            let gui = parsed.by_name("MAA.exe").unwrap();
            (gui.header_start(), gui.data_start() + gui.compressed_size())
        };
        let total = zip.len() as u64;
        let release = Release {
            zip,
            requested: Mutex::new(vec![]),
        };
        let root = tempfile::tempdir().unwrap();
        let partial = root.path().join("thin.zip");
        selected_core_archive(&release, "https://github.com/MaaAssistantArknights/MaaAssistantArknights/releases/download/v1.0.0/fixture.zip", total, &partial, &Cancellation::new()).unwrap();
        assert!(
            release
                .requested
                .lock()
                .unwrap()
                .iter()
                .all(|range| range.end <= begin || range.start >= end)
        );
        let output = root.path().join("out");
        super::super::extract_zip_where(&partial, &output, core_member).unwrap();
        assert_eq!(
            std::fs::read(output.join("MaaCore.dll")).unwrap(),
            vec![1; 512]
        );
        assert!(!output.join("MAA.exe").exists());
    }
}
