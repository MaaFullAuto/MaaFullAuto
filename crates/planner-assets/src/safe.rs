use crate::{Result, invalid};
use std::{
    collections::BTreeSet,
    fs::{self, File, OpenOptions},
    io::{Read, Seek, Write},
    path::{Path, PathBuf},
};
pub fn key(name: &str) -> String {
    use unicode_casefold::UnicodeCaseFold;
    name.case_fold().collect()
}
pub fn relative(name: &str) -> Result<()> {
    if name.len() > 2048 || name.ends_with('/') {
        return Err(invalid("unsafe Windows relative path"));
    }
    planner_runtime::snapshots::safe_path(name)?;
    Ok(())
}
pub fn no_links(path: &Path) -> Result<()> {
    for ancestor in path.ancestors() {
        if let Ok(m) = fs::symlink_metadata(ancestor) {
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                if m.file_attributes() & 0x400 != 0 {
                    return Err(invalid("reparse point rejected"));
                }
            }
            if m.file_type().is_symlink() {
                return Err(invalid("symbolic link rejected"));
            }
        }
    }
    Ok(())
}
pub fn write(path: &Path, data: &[u8]) -> Result<()> {
    no_links(path)?;
    let parent = path.parent().ok_or_else(|| invalid("missing parent"))?;
    fs::create_dir_all(parent)?;
    let mut file = tempfile::Builder::new()
        .prefix(".asset-")
        .tempfile_in(parent)?;
    file.write_all(data)?;
    file.as_file().sync_all()?;
    file.persist_noclobber(path).map_err(|e| e.error)?;
    Ok(())
}
pub fn lock(root: &Path) -> Result<File> {
    named_lock(root, ".cleanup.lock", false)
}
pub fn shared_lock(root: &Path) -> Result<File> {
    named_lock(root, ".cleanup.lock", true)
}
pub fn named_lock(root: &Path, name: &str, shared: bool) -> Result<File> {
    no_links(root)?;
    fs::create_dir_all(root)?;
    let path = root.join(name);
    no_links(&path)?;
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)?;
    if shared {
        fs2::FileExt::lock_shared(&file)?;
    } else {
        fs2::FileExt::lock_exclusive(&file)?;
    }
    Ok(file)
}
pub fn files(root: &Path, max_bytes: u64, max_files: usize) -> Result<Vec<(String, PathBuf)>> {
    fn walk(
        root: &Path,
        current: &Path,
        output: &mut Vec<(String, PathBuf)>,
        total: &mut u64,
        limit: u64,
        max: usize,
    ) -> Result<()> {
        no_links(current)?;
        if current
            .strip_prefix(root)
            .map_err(|_| invalid("output path"))?
            .components()
            .count()
            > 64
        {
            return Err(invalid("output directory depth budget"));
        }
        for entry in fs::read_dir(current)? {
            let path = entry?.path();
            no_links(&path)?;
            if path.is_dir() {
                walk(root, &path, output, total, limit, max)?;
            } else if path.is_file() {
                *total = total
                    .checked_add(path.metadata()?.len())
                    .ok_or_else(|| invalid("output overflow"))?;
                if *total > limit || output.len() >= max {
                    return Err(invalid("output budget exceeded"));
                }
                let name = path
                    .strip_prefix(root)
                    .map_err(|_| invalid("path escaped"))?
                    .to_string_lossy()
                    .replace('\\', "/");
                relative(&name)?;
                output.push((name, path));
            } else {
                return Err(invalid("special output file"));
            }
        }
        Ok(())
    }
    let mut out = vec![];
    let mut total = 0;
    walk(root, root, &mut out, &mut total, max_bytes, max_files)?;
    out.sort_by(|a, b| a.0.cmp(&b.0));
    let mut seen = BTreeSet::new();
    for (name, _) in &out {
        if !seen.insert(key(name)) {
            return Err(invalid("case alias output"));
        }
    }
    Ok(out)
}
/// Runtime owns the bounded authoritative directory validation for every ZIP consumer.
pub fn archive<R: Read + Seek>(reader: R) -> Result<zip::ZipArchive<R>> {
    let archive = planner_runtime::snapshots::checked_zip(reader)?;
    let mut aliases = BTreeSet::new();
    for name in archive.file_names() {
        if !aliases.insert(key(name)) {
            return Err(invalid("ZIP case aliases"));
        }
    }
    Ok(archive)
}
pub fn extract(bytes: &[u8], root: &Path, limit: u64) -> Result<Vec<(String, String)>> {
    let mut archive = archive(std::io::Cursor::new(bytes))?;
    if archive.len() > 10000 {
        return Err(invalid("archive file count"));
    }
    let mut seen = BTreeSet::new();
    let mut total = 0u64;
    let mut files = vec![];
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        planner_runtime::snapshots::safe_path(entry.name())?;
        let name = entry.name().trim_end_matches('/').to_owned();
        relative(&name)?;
        if !seen.insert(key(&name))
            || entry
                .unix_mode()
                .is_some_and(|m| !matches!(m & 0o170000, 0 | 0o100000 | 0o040000))
        {
            return Err(invalid("archive alias or special file"));
        }
        total = total
            .checked_add(entry.size())
            .ok_or_else(|| invalid("archive overflow"))?;
        if total > limit {
            return Err(invalid("archive expansion budget"));
        }
        if entry.is_dir() {
            fs::create_dir_all(root.join(name))?;
            continue;
        }
        let mut data = vec![];
        entry.by_ref().take(limit + 1).read_to_end(&mut data)?;
        if data.len() as u64 != entry.size() {
            return Err(invalid("archive member size"));
        }
        write(&root.join(&name), &data)?;
        files.push((name, crate::sha256(&data)));
    }
    Ok(files)
}
pub fn member(bytes: &[u8], name: &str, size: u64) -> Result<Vec<u8>> {
    relative(name)?;
    let mut archive = archive(std::io::Cursor::new(bytes))?;
    if archive.len() > 100000 {
        return Err(invalid("container entry budget"));
    }
    let matches = (0..archive.len())
        .filter_map(|i| {
            archive
                .by_index(i)
                .ok()
                .and_then(|v| (v.name() == name).then_some(i))
        })
        .collect::<Vec<_>>();
    if matches.len() != 1 {
        return Err(invalid("missing or duplicate selected member"));
    }
    let mut entry = archive.by_index(matches[0])?;
    if entry.size() != size
        || entry
            .unix_mode()
            .is_some_and(|m| !matches!(m & 0o170000, 0 | 0o100000))
    {
        return Err(invalid("member size or type"));
    }
    let mut out = vec![];
    entry.by_ref().take(size + 1).read_to_end(&mut out)?;
    if out.len() as u64 != size {
        return Err(invalid("short member"));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn archive(names: &[&str]) -> Vec<u8> {
        let mut z = zip::ZipWriter::new(std::io::Cursor::new(vec![]));
        for name in names {
            z.start_file(
                *name,
                zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Stored),
            )
            .unwrap();
            z.write_all(b"fixture").unwrap();
        }
        z.finish().unwrap().into_inner()
    }
    #[test]
    fn windows_names_and_archive_aliases_fail_closed() {
        for name in [
            "../escape",
            "/absolute",
            "a\\b",
            "a:b",
            "CON.png",
            "dir/LPT1.txt",
            "dir/com¹.log",
            "tail.",
            "tail ",
            "a//b",
            "./file",
        ] {
            assert!(relative(name).is_err(), "{name}");
        }
        for names in [
            vec!["../escape"],
            vec!["A/file", "a/FILE"],
            vec!["NUL.txt"],
            vec!["a", "a/b"],
        ] {
            let root = tempfile::tempdir().unwrap();
            assert!(extract(&archive(&names), root.path(), 1024).is_err());
        }
    }
    #[test]
    fn archive_crc_and_expansion_budget_are_checked() {
        let root = tempfile::tempdir().unwrap();
        let bytes = archive(&["valid/file"]);
        assert!(extract(&bytes, root.path(), 1).is_err());
        let root = tempfile::tempdir().unwrap();
        let mut bytes = bytes;
        let pos = bytes.windows(7).position(|b| b == b"fixture").unwrap();
        bytes[pos] ^= 1;
        assert!(extract(&bytes, root.path(), 1024).is_err());
    }
    #[test]
    fn links_and_ancestor_links_are_rejected() {
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("target");
        fs::create_dir(&target).unwrap();
        let link = root.path().join("link");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&target, &link).unwrap();
        #[cfg(windows)]
        {
            use std::os::windows::fs::symlink_dir;
            if let Err(error) = symlink_dir(&target, &link) {
                assert_eq!(error.raw_os_error(), Some(1314));
                return;
            }
        }
        assert!(no_links(&link.join("future/file")).is_err());
    }
}

#[cfg(test)]
mod duplicate_zip_test {
    use super::*;
    #[test]
    fn exact_duplicates_cannot_hide_behind_ziparchive_deduplication() {
        let mut z = zip::ZipWriter::new(std::io::Cursor::new(vec![]));
        for name in ["a", "b"] {
            z.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            z.write_all(b"data").unwrap();
        }
        let mut data = z.finish().unwrap().into_inner();
        let headers = (0..data.len() - 4)
            .filter_map(|p| {
                if &data[p..p + 4] == b"PK\x03\x04" {
                    Some(p + 30)
                } else if &data[p..p + 4] == b"PK\x01\x02" {
                    Some(p + 46)
                } else {
                    None
                }
            })
            .collect::<Vec<_>>();
        for p in headers {
            if data[p] == b'b' {
                data[p] = b'a';
            }
        }
        assert_eq!(
            zip::ZipArchive::new(std::io::Cursor::new(&data))
                .unwrap()
                .len(),
            1
        );
        assert!(archive(std::io::Cursor::new(data)).is_err());
    }
}

#[cfg(test)]
mod shared_component_tests {
    use super::*;
    #[test]
    fn uses_runtime_device_alias_policy_without_allowing_directory_ids() {
        for name in [
            "COM¹.txt",
            "LPT².log",
            "CONIN$.png",
            "CONOUT$",
            "COM3 .ab",
            "NUL .png",
            "a\u{0085}b",
        ] {
            assert!(relative(name).is_err());
        }
        for name in ["", "resource/", "resource//"] {
            assert!(relative(name).is_err());
        }
        assert!(relative("活动/资源.png").is_ok());
        assert!(relative(&format!("{}.png", "😀".repeat(128))).is_err());
    }
}
