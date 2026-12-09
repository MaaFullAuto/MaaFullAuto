//! Raw daemon diagnostics. Execution evidence and WebUI logs have separate stores.
use chrono::{DateTime, TimeDelta, Utc};
use std::{
    fs::{self, Metadata, OpenOptions},
    io::{self, Write},
    path::Path,
    sync::Mutex,
};

const LOG: &str = "daemon.log";
const RETENTION: TimeDelta = TimeDelta::days(1);
// The daemon's Windows owner lock excludes other daemon processes. Diagnostics
// from its threads and periodic housekeeping also need to serialize rotation.
static WRITER: Mutex<()> = Mutex::new(());

pub(crate) fn report(directory: &Path, message: std::fmt::Arguments<'_>) {
    let message = message.to_string();
    let _ = writeln!(io::stderr().lock(), "{message}");
    if let Err(error) = append(directory, Utc::now(), &message) {
        let _ = writeln!(io::stderr().lock(), "daemon diagnostic log: {error}");
    }
}

pub(crate) fn append(directory: &Path, now: DateTime<Utc>, message: &str) -> io::Result<()> {
    let _writer = WRITER.lock().expect("daemon log lock poisoned");
    rotate(directory, now)?;
    // Close the handle after each write, including on Windows. The daemon
    // never inherits or keeps an open handle to a potentially expired file.
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(directory.join(LOG))?;
    writeln!(file, "{} {message}", now.to_rfc3339())
}

fn regular_file(metadata: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return false;
        }
    }
    metadata.is_file()
}

fn rotate(directory: &Path, now: DateTime<Utc>) -> io::Result<()> {
    let active = directory.join(LOG);
    let metadata = match fs::symlink_metadata(&active) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    if !regular_file(&metadata) {
        return Err(io::Error::other("daemon.log is not a regular file"));
    }
    let modified: DateTime<Utc> = metadata.modified()?.into();
    if modified.date_naive() >= now.date_naive() {
        return Ok(());
    }
    if expired(modified, now) {
        return fs::remove_file(active);
    }
    let date = modified.format("%Y-%m-%d");
    // A clock rollback can create more than one log for the same date.
    let nonce = rand::random::<u64>();
    let archive = directory.join(format!("{LOG}.{date}.{nonce:016x}"));
    match fs::symlink_metadata(&archive) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => fs::rename(active, archive),
        Err(error) => Err(error),
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "daemon log archive",
        )),
    }
}

fn expired(modified: DateTime<Utc>, now: DateTime<Utc>) -> bool {
    now.signed_duration_since(modified) >= RETENTION
}

#[cfg(any(windows, test))]
pub(crate) fn maintain(directory: &Path, now: DateTime<Utc>) -> io::Result<()> {
    let _writer = WRITER.lock().expect("daemon log lock poisoned");
    rotate(directory, now).and(prune(directory, now))
}

#[cfg(any(windows, test))]
fn prune(directory: &Path, now: DateTime<Utc>) -> io::Result<()> {
    let mut result = Ok(());
    for entry in fs::read_dir(directory)? {
        let attempt = (|| {
            let entry = entry?;
            if !entry.file_name().to_str().is_some_and(is_archive) {
                return Ok(());
            }
            let metadata = fs::symlink_metadata(entry.path())?;
            if regular_file(&metadata) && expired(metadata.modified()?.into(), now) {
                fs::remove_file(entry.path())?;
            }
            Ok(())
        })();
        result = result.and(attempt);
    }
    result
}

#[cfg(any(windows, test))]
fn is_archive(name: &str) -> bool {
    let Some((date, nonce)) = name
        .strip_prefix("daemon.log.")
        .and_then(|tail| tail.split_once('.'))
    else {
        return false;
    };
    date.len() == 10
        && chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d")
            .is_ok_and(|parsed| parsed.format("%Y-%m-%d").to_string() == date)
        && nonce.len() == 16
        && nonce
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::FileTimes;

    fn at(stamp: &str) -> DateTime<Utc> {
        stamp.parse().unwrap()
    }

    fn stamp(path: &Path, time: DateTime<Utc>) {
        OpenOptions::new()
            .write(true)
            .open(path)
            .unwrap()
            .set_times(FileTimes::new().set_modified(time.into()))
            .unwrap();
    }

    #[test]
    fn same_day_reopens_append_and_an_idle_day_transition_rotates() {
        let root = tempfile::tempdir().unwrap();
        let active = root.path().join(LOG);
        let before = at("2026-11-30T23:55:00Z");
        let midnight = at("2026-12-01T00:00:00Z");
        append(root.path(), before, "first daemon").unwrap();
        stamp(&active, before);
        append(root.path(), before, "replacement daemon").unwrap();
        stamp(&active, before);
        maintain(root.path(), midnight).unwrap();
        assert!(!active.exists());
        let archive = fs::read_dir(root.path())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .next()
            .unwrap();
        assert!(is_archive(archive.file_name().unwrap().to_str().unwrap()));
        let archived = fs::read_to_string(&archive).unwrap();
        assert!(archived.contains("first daemon"));
        assert!(archived.contains("replacement daemon"));
        append(root.path(), midnight, "next day").unwrap();
        stamp(&active, midnight);
        maintain(root.path(), before + RETENTION).unwrap();
        assert!(!archive.exists());
        assert!(fs::read_to_string(active).unwrap().contains("next day"));
    }

    #[test]
    fn stale_active_file_expires_on_startup_and_unrelated_evidence_is_preserved() {
        let root = tempfile::tempdir().unwrap();
        let old = at("2026-11-26T00:00:00Z");
        let startup = at("2026-12-01T00:00:00Z");
        let active = root.path().join(LOG);
        let backup = root.path().join("daemon.log.backup");
        let malformed = root.path().join("daemon.log.2026-02-30.0123456789abcdef");
        let directory = root.path().join("daemon.log.2026-11-26.0123456789abcdef");
        let operations = root.path().join("operations");
        fs::create_dir(&directory).unwrap();
        fs::create_dir(&operations).unwrap();
        for path in [
            &active,
            &backup,
            &malformed,
            &operations.join("callback.jsonl"),
        ] {
            fs::write(path, "original").unwrap();
            stamp(path, old);
        }
        maintain(root.path(), startup).unwrap();
        assert!(!active.exists());
        assert!(backup.is_file());
        assert!(malformed.is_file());
        assert!(directory.is_dir());
        assert!(operations.join("callback.jsonl").is_file());
    }

    #[cfg(windows)]
    #[test]
    fn rotation_retries_after_a_reader_releases_its_windows_handle() {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};

        let root = tempfile::tempdir().unwrap();
        let active = root.path().join(LOG);
        let old = at("2026-11-30T23:55:00Z");
        let now = at("2026-12-01T00:00:00Z");
        fs::write(&active, "legacy daemon").unwrap();
        stamp(&active, old);
        let reader = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(&active)
            .unwrap();
        assert!(maintain(root.path(), now).is_err());
        assert_eq!(fs::read_to_string(&active).unwrap(), "legacy daemon");
        drop(reader);
        maintain(root.path(), now).unwrap();
        assert!(!active.exists());
    }
}
