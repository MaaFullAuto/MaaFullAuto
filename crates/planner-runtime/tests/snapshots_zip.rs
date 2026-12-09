#![cfg(windows)]
use planner_runtime::snapshots;
use std::{
    fs,
    io::{Cursor, Write},
};
fn fixture(zip64: bool) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(Cursor::new(vec![]));
    if zip64 {
        writer.set_zip64_comment(Some("bounded ZIP64 fixture"));
    }
    for (name, data) in [
        ("resource/a.png", b"first".as_slice()),
        ("resource/b.png", b"second".as_slice()),
    ] {
        writer
            .start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        writer.write_all(data).unwrap();
    }
    writer.finish().unwrap().into_inner()
}
fn duplicate_names(mut data: Vec<u8>) -> Vec<u8> {
    let names = (0..data.len() - 4)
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
    for p in names {
        if data.get(p..p + 14) == Some(b"resource/b.png") {
            data[p + 9] = b'a';
        }
    }
    data
}
#[test]
fn exact_duplicate_members_fail_before_extraction_for_zip_and_zip64() {
    for zip64 in [false, true] {
        let bytes = duplicate_names(fixture(zip64));
        assert_eq!(
            zip::ZipArchive::new(Cursor::new(&bytes)).unwrap().len(),
            1,
            "fixture must reproduce upstream deduplication"
        );
        let root = tempfile::tempdir().unwrap();
        let archive = root.path().join("input.zip");
        fs::write(&archive, bytes).unwrap();
        let output = root.path().join("output");
        let error = snapshots::extract_zip(&archive, &output).unwrap_err();
        assert!(error.to_string().contains("duplicate ZIP"));
        assert!(!output.exists());
    }
}
#[test]
fn bounded_single_disk_zip64_keeps_existing_resource_archive_support() {
    let root = tempfile::tempdir().unwrap();
    let archive = root.path().join("input.zip");
    fs::write(&archive, fixture(true)).unwrap();
    let output = root.path().join("output");
    snapshots::extract_zip(&archive, &output).unwrap();
    assert_eq!(fs::read(output.join("resource/a.png")).unwrap(), b"first");
    assert_eq!(fs::read(output.join("resource/b.png")).unwrap(), b"second");
}
#[test]
fn multi_disk_and_unbounded_zip64_counts_fail_before_archive_allocation() {
    let mut normal = fixture(false);
    let end = normal.windows(4).rposition(|b| b == b"PK\x05\x06").unwrap();
    normal[end + 4] = 1;
    assert!(snapshots::checked_zip(Cursor::new(normal)).is_err());
    let bytes = fixture(true);
    let locator = bytes.windows(4).rposition(|b| b == b"PK\x06\x07").unwrap();
    let end64 = bytes.windows(4).rposition(|b| b == b"PK\x06\x06").unwrap();
    let end = bytes.windows(4).rposition(|b| b == b"PK\x05\x06").unwrap();
    let mut multi = bytes.clone();
    multi[locator + 16..locator + 20].copy_from_slice(&2u32.to_le_bytes());
    assert!(snapshots::checked_zip(Cursor::new(multi)).is_err());
    let mut huge = bytes;
    for p in [end64 + 24, end64 + 32] {
        huge[p..p + 8].copy_from_slice(&100001u64.to_le_bytes());
    }
    huge[end + 8..end + 12].fill(255);
    let error = snapshots::checked_zip(Cursor::new(huge)).err().unwrap();
    assert!(error.to_string().contains("entry budget"));
}

#[test]
fn windows_device_aliases_and_unicode_control_are_rejected_before_output() {
    for name in [
        "COM¹.txt",
        "COM².png",
        "com³",
        "LPT¹.txt",
        "LPT²",
        "lpt³.bin",
        "CONIN$",
        "CONOUT$.txt",
        "CON .png",
        "COM1 .txt",
        "LPT³ .log",
        "NUL .txt",
        "a\u{0085}b.txt",
    ] {
        assert!(snapshots::safe_component(name).is_err(), "{name:?}");
        let root = tempfile::tempdir().unwrap();
        let mut z = zip::ZipWriter::new(Cursor::new(vec![]));
        z.start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        z.write_all(b"not a device access").unwrap();
        let bytes = z.finish().unwrap().into_inner();
        let archive = root.path().join("input.zip");
        fs::write(&archive, bytes).unwrap();
        let output = root.path().join("output");
        assert!(snapshots::extract_zip(&archive, &output).is_err());
        assert!(!output.exists());
    }
    for name in ["资源/普通图片.png", "角色·立绘.txt", "😀.png"] {
        assert!(snapshots::safe_path(name).is_ok());
    }
    assert!(snapshots::safe_component(&"😀".repeat(128)).is_err());
    assert!(snapshots::safe_component(&"😀".repeat(127)).is_ok());
    assert!(
        snapshots::safe_path(
            &std::iter::repeat_n("directory", 240)
                .collect::<Vec<_>>()
                .join("/")
        )
        .is_err()
    );
    assert!(snapshots::safe_path("resource/").is_ok());
    assert!(snapshots::safe_path("resource//").is_err());
}
