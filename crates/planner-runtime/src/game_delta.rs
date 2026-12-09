//! Official Android APK upgrade metadata and verified differential staging.
use crate::{
    Error, Result, apk,
    cancellation::Cancellation,
    game_update::{APK_HOST, LatestApk},
    http::{Client, Request},
    process::{ProcessRunner, invocation},
};
use md5::{Digest, Md5};
use serde::Deserialize;
use sha2::Sha256;
use std::{
    fs::{self, File},
    io::{Cursor, Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};

const UPDATE_API: &str = "https://launcher.hypergryph.com/api/game/get_latest_game_info";
const TOOL_URL: &str = "https://github.com/sisong/HDiffPatch/releases/download/v5.1.3/hdiffpatch_v5.1.3_bin_windows64.zip";
const TOOL_SHA256: &str = "77f141386e5d8f785c1c846e10fbbc19b6c05aa00e3f59cc44670fb3f0e2ae94";
const TOOL_SIZE: usize = 960_575;
const DISK_RESERVE: u64 = 1024 * 1024 * 1024;
pub(crate) const APK_LIMIT: u64 = 2 * DISK_RESERVE;

fn invalid(reason: &str) -> Error {
    Error::Invalid(reason.into())
}

pub(crate) fn check_cancel(cancel: &Cancellation) -> Result<()> {
    if cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }
    Ok(())
}

pub(crate) struct InstalledRelease {
    pub version: String,
    pub signer: String,
    pub size: u64,
}

pub(crate) fn signer_sha256(dumpsys: &str) -> Option<String> {
    let mut rows = dumpsys
        .lines()
        .filter_map(|line| line.trim().strip_prefix("Signatures: [")?.strip_suffix(']'));
    let parts: Vec<_> = rows.next()?.split(':').collect();
    if rows.next().is_some()
        || parts.len() != 32
        || !parts
            .iter()
            .all(|part| part.len() == 2 && part.bytes().all(|byte| byte.is_ascii_hexdigit()))
    {
        return None;
    }
    Some(parts.concat().to_ascii_uppercase())
}

/// Only a single base APK can be passed to the official single-file patcher.
/// This pathname is also passed as an ADB shell argument.
pub(crate) fn base_apk_path(output: &str) -> Option<&str> {
    let mut lines = output.lines();
    let path = lines.next()?.strip_prefix("package:")?;
    let relative = path.strip_prefix("/data/app/")?;
    if lines.next().is_some()
        || !relative.ends_with("/base.apk")
        || !relative.split('/').all(|part| {
            !matches!(part, "" | "." | "..")
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"_.=+~-".contains(&byte))
        })
    {
        return None;
    }
    Some(path)
}

#[derive(Deserialize)]
struct Receipt {
    md5: String,
    package_size: String,
}
impl Receipt {
    fn size(&self) -> Result<u64> {
        if self.md5.len() != 32 || !self.md5.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(invalid("invalid APK artifact checksum"));
        }
        self.package_size
            .parse::<u64>()
            .ok()
            .filter(|size| (1..=APK_LIMIT).contains(size))
            .ok_or_else(|| invalid("invalid APK artifact size"))
    }

    fn verify(&self, path: &Path, cancel: &Cancellation) -> Result<()> {
        crate::cache::reject_reparse(path)?;
        let mut input = File::open(path)?;
        if input.metadata()?.len() != self.size()? {
            return Err(invalid("APK artifact length differs from official receipt"));
        }
        let mut digest = Md5::new();
        let mut buffer = [0; 64 * 1024];
        loop {
            check_cancel(cancel)?;
            let count = input.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            digest.update(&buffer[..count]);
        }
        if !hex::encode(digest.finalize()).eq_ignore_ascii_case(&self.md5) {
            return Err(invalid("APK artifact MD5 differs from official receipt"));
        }
        Ok(())
    }
}

#[derive(Deserialize)]
struct FileReceipt {
    url: String,
    #[serde(flatten)]
    receipt: Receipt,
}

#[derive(Deserialize)]
struct UpdateInfo {
    source_package: Option<Receipt>,
    patch: Option<FileReceipt>,
    package: Option<FileReceipt>,
}

#[derive(Deserialize)]
struct UpdateResponse {
    action: i64,
    update_type: i64,
    client_version: String,
    update_info: Option<UpdateInfo>,
}
struct Delta {
    source: Receipt,
    patch: FileReceipt,
    target: Receipt,
}

fn patch_for_response(body: &[u8], source_size: u64, latest: &LatestApk) -> Result<Option<Delta>> {
    let response: UpdateResponse = serde_json::from_slice(body)?;
    if response.action != 1
        || response.update_type != 1
        || response.client_version != latest.metadata.version_name
    {
        return Ok(None);
    }
    let Some(UpdateInfo {
        source_package: Some(source),
        patch: Some(patch),
        package: Some(target),
    }) = response.update_info
    else {
        return Ok(None);
    };
    if source.size()? != source_size
        || target.url != latest.url
        || patch.receipt.size()? >= target.receipt.size()?
    {
        return Ok(None);
    }
    let url = reqwest::Url::parse(&patch.url)
        .map_err(|_| invalid("invalid official Android patch URL"))?;
    if url.scheme() != "https"
        || url.host_str() != Some(APK_HOST)
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || url.fragment().is_some()
        || !url.path().contains("/Android/")
        || !url.path().contains("/patches/")
    {
        return Err(invalid("unexpected official Android patch URL"));
    }
    Ok(Some(Delta {
        source,
        patch,
        target: target.receipt,
    }))
}

fn query(
    client: &dyn Client,
    installed: &InstalledRelease,
    latest: &LatestApk,
) -> Result<Option<Delta>> {
    if installed.version.len() > 64
        || installed.version.split('.').count() != 3
        || installed
            .version
            .split('.')
            .any(|part| part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()))
        || !(1..=APK_LIMIT).contains(&installed.size)
    {
        return Ok(None);
    }
    let mut url = reqwest::Url::parse(UPDATE_API).map_err(|_| invalid("APK update API URL"))?;
    url.query_pairs_mut().extend_pairs([
        ("appcode", "GzD1CpaWgmSq1wew"),
        ("channel", "1"),
        ("sub_channel", "1"),
        ("platform", "Android"),
        ("source", "game"),
        ("version", &installed.version),
        ("size", &installed.size.to_string()),
        ("sign", &installed.signer),
    ]);
    let mut request = Request::get(url.as_str(), 64 * 1024);
    request.required_status = Some(200);
    request.exact_url = true;
    let response = client.send(&request)?;
    if response.status != 200 || response.url != request.url {
        return Err(invalid("APK update API status or URL changed"));
    }
    patch_for_response(&response.body, installed.size, latest)
}

fn tool(client: &dyn Client, directory: &Path) -> Result<PathBuf> {
    let mut request = Request::get(TOOL_URL, TOOL_SIZE as u64);
    request.required_status = Some(200);
    request.identity_encoding = true;
    let response = client.send(&request)?;
    if response.status != 200
        || response.body.len() != TOOL_SIZE
        || hex::encode(Sha256::digest(&response.body)) != TOOL_SHA256
    {
        return Err(invalid("hpatchz archive differs from pinned release"));
    }
    let mut archive = crate::snapshots::checked_zip(Cursor::new(response.body))?;
    let mut entry = archive.by_name("windows64/hpatchz.exe")?;
    let path = directory.join("hpatchz.exe");
    let mut executable = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)?;
    std::io::copy(&mut entry, &mut executable)?;
    executable.flush()?;
    Ok(path)
}

pub(crate) struct Preparation<'a> {
    pub client: &'a dyn Client,
    pub latest: &'a LatestApk,
    pub runner: &'a dyn ProcessRunner,
    pub cancel: &'a Cancellation,
}
impl Preparation<'_> {
    /// Any failure is confined to disposable staging, before the caller's
    /// installation fence. A successful result leaves only the new APK.
    pub fn prepare(
        &self,
        installed: &InstalledRelease,
        directory: &Path,
        destination: &Path,
        pull: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<bool> {
        check_cancel(self.cancel)?;
        let Some(delta) = query(self.client, installed, self.latest)? else {
            return Ok(false);
        };
        check_cancel(self.cancel)?;
        let capacity = delta.source.size()?
            + delta.patch.receipt.size()?
            + delta.target.size()?
            + DISK_RESERVE;
        if fs2::available_space(directory)? < capacity {
            return Ok(false);
        }
        let staging = tempfile::Builder::new()
            .prefix(".delta-")
            .tempdir_in(directory)?;
        let source = staging.path().join("source.apk");
        pull(&source)?;
        delta.source.verify(&source, self.cancel)?;
        let executable = tool(self.client, staging.path())?;
        check_cancel(self.cancel)?;

        let mut request = Request::get(&delta.patch.url, delta.patch.receipt.size()?);
        request.timeout = Duration::from_secs(180);
        request.required_status = Some(200);
        request.exact_url = true;
        request.identity_encoding = true;
        let diff = staging.path().join("update.hdiff");
        let response = {
            let mut file = File::create(&diff)?;
            self.client.download(
                &request,
                &mut crate::game_update::CancelWriter {
                    file: &mut file,
                    cancel: self.cancel,
                },
            )?
        };
        if response.status != 200 || response.url != delta.patch.url {
            return Err(invalid("official APK patch status or URL changed"));
        }
        delta.patch.receipt.verify(&diff, self.cancel)?;

        check_cancel(self.cancel)?;
        let path = |path: &Path| -> Result<String> {
            path.to_str()
                .map(str::to_owned)
                .ok_or_else(|| invalid("nonUTF8 APK patch path"))
        };
        let diff = path(&diff)?;
        let report = self.runner.run(&invocation(
            &executable,
            &["-info", &diff],
            Duration::from_secs(10),
        ))?;
        let declared_size = |key: &str| -> Option<u64> {
            std::str::from_utf8(&report.stdout)
                .ok()?
                .lines()
                .find_map(|line| line.trim().strip_prefix(key)?.trim().parse().ok())
        };
        if declared_size("saved oldDataSize:") != Some(delta.source.size()?)
            || declared_size("saved newDataSize:") != Some(delta.target.size()?)
        {
            return Err(invalid("hpatchz APK sizes differ from official receipts"));
        }
        check_cancel(self.cancel)?;
        let output = staging.path().join("patched.apk");
        self.runner.run(&invocation(
            &executable,
            &["-s-64m", &path(&source)?, &diff, &path(&output)?],
            Duration::from_secs(180),
        ))?;
        delta.target.verify(&output, self.cancel)?;
        if apk::read_apk(&output)? != self.latest.metadata {
            return Err(invalid("patched APK differs from official target manifest"));
        }
        check_cancel(self.cancel)?;
        fs::rename(output, destination)?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{apk::ApkInfo, game_update::PACKAGE};
    use serde_json::json;

    fn latest() -> LatestApk {
        LatestApk {
            url: "https://ak.hycdn.cn/game.apk".into(),
            metadata: ApkInfo {
                package: PACKAGE.into(),
                version_code: 211,
                version_name: "2.8.01".into(),
            },
            checked_at: 1000,
        }
    }

    #[test]
    fn accepted_delta_requires_a_source_receipt_and_the_pinned_official_target() {
        let target = latest();
        let mut payload = json!({
            "action":1,"update_type":1,"client_version":"2.8.01",
            "update_info":{
                "source_package":{"md5":"73a3d436fb3ebf65ce5db8728e0336d2","package_size":"1934292597"},
                "patch":{"md5":"5d506095831897b95f0cf392a75c47e1","package_size":"245712402","url":"https://ak.hycdn.cn/game/Android/patches/2791"},
                "package":{"md5":"61c8d022be013ce4ae20323c714812c3","package_size":"2000226133","url":target.url}
            }
        });
        let parse = |p: &serde_json::Value, size| {
            patch_for_response(&serde_json::to_vec(p).unwrap(), size, &target)
        };
        let size = 1_934_292_597;
        assert!(parse(&payload, size).unwrap().is_some());
        assert!(parse(&payload, size - 1).unwrap().is_none());
        for (key, changed) in [
            ("/update_type", json!(0)),
            ("/action", json!(0)),
            ("/client_version", json!("2.8.02")),
            ("/update_info/source_package", json!(null)),
            (
                "/update_info/package/url",
                json!("https://ak.hycdn.cn/other.apk"),
            ),
            ("/update_info/patch/package_size", json!("2000226133")),
        ] {
            let mut other = payload.clone();
            *other.pointer_mut(key).unwrap() = changed;
            assert!(parse(&other, size).unwrap().is_none(), "{key}");
        }
        payload["update_info"]["patch"]["url"] =
            json!("https://outside.invalid/game/Android/patches/x");
        assert!(parse(&payload, size).is_err());
    }

    #[test]
    fn file_checks_reject_same_size_corruption_and_respect_cancellation() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("sample");
        fs::write(&path, b"abc").unwrap();
        let receipt = Receipt {
            md5: hex::encode(Md5::digest(b"abc")),
            package_size: "3".into(),
        };
        let cancel = Cancellation::new();
        receipt.verify(&path, &cancel).unwrap();
        fs::write(&path, b"abd").unwrap();
        assert!(receipt.verify(&path, &cancel).is_err());
        cancel.cancel();
        assert!(matches!(
            receipt.verify(&path, &cancel),
            Err(Error::Cancelled)
        ));
    }

    #[test]
    fn installed_artifact_identity_rejects_split_and_shell_unsafe_paths() {
        let valid = "package:/data/app/~~A==/com.hypergryph.arknights-B==/base.apk\r\n";
        assert!(base_apk_path(valid).is_some());
        assert!(base_apk_path(&format!("{valid}package:/data/app/b/split_abi.apk")).is_none());
        assert!(base_apk_path("package:/data/app/../x/base.apk").is_none());
        assert!(base_apk_path("package:/data/app/a;x/base.apk").is_none());
        let signer = ["a1"; 32].join(":");
        assert_eq!(
            signer_sha256(&format!("  Signatures: [{signer}]\n")).unwrap(),
            "A1".repeat(32)
        );
        assert!(signer_sha256(&format!("Signatures: [{signer}, {signer}]")).is_none());
    }
}
