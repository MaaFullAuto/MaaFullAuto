//! Explicit account observation. Credentials stay in this preparation thread,
//! behind a per-file OS lock; only game observations may cross into a worker.
use crate::security;
use planner_core::config::{Profile, Snapshot};
use planner_runtime::cancellation::Cancellation;
use serde::{Deserialize, Serialize};
use skland_api::{AuthInfo, Binding, CharacterInfo, ClientOptions};
#[cfg(windows)]
use std::fs::OpenOptions;
use std::{
    fs,
    io::{Read, Write},
    path::Path,
    sync::{Mutex, OnceLock},
    time::Duration,
};
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("account operation cancelled")]
    Cancelled,
    #[error("account authentication failed")]
    Authentication,
    #[error("account observation is incomplete or invalid")]
    Observation,
    #[error("no matching Official Arknights character binding")]
    NoOfficialBinding,
    #[error("multiple Official Arknights characters match the configured name")]
    AmbiguousCharacter,
    #[error("private authentication storage unavailable")]
    Storage,
    #[error("authentication file is in use")]
    Busy,
    #[error("shared emulator requires a phone in the account credential")]
    LoginPhoneRequired,
    #[error("two accounts on this emulator have the same visible Official login")]
    AmbiguousLogin,
}
pub type Result<T> = std::result::Result<T, Error>;
#[derive(Clone, Serialize, Deserialize)]
pub struct Observation {
    pub profile: String,
    pub character_name: String,
    pub fetched_at: i64,
    pub store_ts: i64,
    pub info: CharacterInfo,
}
impl Observation {
    pub fn context(&self) -> Result<serde_json::Value> {
        Ok(
            serde_json::json!({"profile":self.profile,"character_name":self.character_name,"fetched_at":self.fetched_at,"store_ts":self.store_ts,"inventory":self.info.inventory().map_err(|_|Error::Observation)?,"depot":self.info.depot().map_err(|_|Error::Observation)?,"overview":self.info.overview(self.fetched_at).map_err(|_|Error::Observation)?}),
        )
    }
}
pub trait Source: Send + Sync {
    fn fetch(
        &self,
        snapshot: &Snapshot,
        profile: &str,
        now: i64,
        cancel: &Cancellation,
    ) -> Result<Observation>;
}
#[derive(Default)]
pub struct NativeSource {
    pub options: ClientOptions,
}

fn account_runtime() -> Result<&'static tokio::runtime::Runtime> {
    static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    static INITIALIZING: Mutex<()> = Mutex::new(());
    if let Some(runtime) = RUNTIME.get() {
        return Ok(runtime);
    }
    let _initializing = INITIALIZING.lock().map_err(|_| Error::Storage)?;
    if let Some(runtime) = RUNTIME.get() {
        return Ok(runtime);
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .map_err(|_| Error::Storage)?;
    Ok(RUNTIME.get_or_init(|| runtime))
}

fn check(cancel: &Cancellation) -> Result<()> {
    if cancel.is_cancelled() {
        Err(Error::Cancelled)
    } else {
        Ok(())
    }
}
fn read_auth(path: &Path) -> Result<AuthInfo> {
    planner_runtime::cache::reject_reparse(path).map_err(|_| Error::Storage)?;
    security::protect(path).map_err(|_| Error::Storage)?;
    let mut bytes = Vec::new();
    fs::File::open(path)
        .map_err(|_| Error::Storage)?
        .take(65537)
        .read_to_end(&mut bytes)
        .map_err(|_| Error::Storage)?;
    if bytes.len() > 65536 {
        return Err(Error::Storage);
    }
    let auth: AuthInfo = serde_json::from_slice(&bytes).map_err(|_| Error::Authentication)?;
    auth.validate().map_err(|_| Error::Authentication)?;
    Ok(auth)
}
/// Read the atomically published credentials locally. Only the visible Official login goes to Core.
pub(crate) fn switch_account_name(
    directory: &Path,
    profile: &Profile,
    cancel: &Cancellation,
) -> Result<Option<String>> {
    if profile.emulator_peers.is_empty() {
        return Ok(None);
    }
    check(cancel)?;
    security::checked_directory(directory).map_err(|_| Error::Storage)?;
    let visible_login = |name: &str| -> Result<Option<String>> {
        if !planner_core::config::valid_profile_name(name) {
            return Err(Error::Storage);
        }
        let path = directory.join(format!("{name}.json"));
        if !path.try_exists().map_err(|_| Error::Storage)? {
            return Ok(None);
        }
        // AuthInfo validates the 11 ASCII digits before slicing.
        Ok(read_auth(&path)?
            .phone
            .map(|phone| format!("{}****{}", &phone[..3], &phone[7..])))
    };
    let login = visible_login(&profile.name)?.ok_or(Error::LoginPhoneRequired)?;
    for peer in &profile.emulator_peers {
        check(cancel)?;
        if visible_login(peer).is_ok_and(|other| other.as_deref() == Some(login.as_str())) {
            return Err(Error::AmbiguousLogin);
        }
    }
    Ok(Some(login))
}
fn persist(path: &Path, auth: &AuthInfo) -> Result<()> {
    let directory = path.parent().ok_or(Error::Storage)?;
    let mut pending = tempfile::NamedTempFile::new_in(directory).map_err(|_| Error::Storage)?;
    security::protect(pending.path()).map_err(|_| Error::Storage)?;
    let bytes = serde_json::to_vec(auth).map_err(|_| Error::Storage)?;
    pending.write_all(&bytes).map_err(|_| Error::Storage)?;
    pending.as_file().sync_all().map_err(|_| Error::Storage)?;
    planner_runtime::cache::reject_reparse(path).map_err(|_| Error::Storage)?;
    pending.persist(path).map_err(|_| Error::Storage)?;
    security::protect(path).map_err(|_| Error::Storage)?;
    Ok(())
}
#[cfg(windows)]
fn lock_credentials(path: &Path, cancel: &Cancellation) -> Result<fs::File> {
    use planner_runtime::process::{WaitEvent, wait_handles};
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use windows_sys::Win32::{
        Foundation::ERROR_IO_PENDING,
        Storage::FileSystem::{FILE_FLAG_OVERLAPPED, LOCKFILE_EXCLUSIVE_LOCK, LockFileEx},
        System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED},
    };

    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .custom_flags(FILE_FLAG_OVERLAPPED)
        .open(path)
        .map_err(|_| Error::Storage)?;
    planner_runtime::cache::reject_reparse(path).map_err(|_| Error::Storage)?;
    security::protect(path).map_err(|_| Error::Storage)?;

    let operation = WaitEvent::new().map_err(|_| Error::Storage)?;
    let cancelled = cancel.event().map_err(|_| Error::Storage)?;
    let handle = lock.as_raw_handle();
    let mut pending = OVERLAPPED {
        hEvent: operation.handle(),
        ..unsafe { std::mem::zeroed() }
    };
    if unsafe {
        LockFileEx(
            handle,
            LOCKFILE_EXCLUSIVE_LOCK,
            0,
            u32::MAX,
            u32::MAX,
            &mut pending,
        )
    } != 0
    {
        return Ok(lock);
    }
    if std::io::Error::last_os_error().raw_os_error() != Some(ERROR_IO_PENDING as i32) {
        return Err(Error::Storage);
    }
    let outcome = wait_handles(
        &[operation.handle(), cancelled.handle()],
        Some(Duration::from_secs(30)),
    );
    let mut transferred = 0;
    if matches!(outcome, Ok(Some(0))) {
        return if unsafe { GetOverlappedResult(handle, &pending, &mut transferred, 0) } != 0 {
            Ok(lock)
        } else {
            Err(Error::Storage)
        };
    }
    // The operation may finish concurrently with cancellation. Drain it before
    // the stack OVERLAPPED goes away. Closing the file releases any raced lock.
    unsafe {
        CancelIoEx(handle, &pending);
        GetOverlappedResult(handle, &pending, &mut transferred, 1);
    }
    match outcome {
        Ok(Some(_)) => Err(Error::Cancelled),
        Ok(None) => Err(Error::Busy),
        Err(_) => Err(Error::Storage),
    }
}

#[cfg(not(windows))]
fn lock_credentials(_path: &Path, _cancel: &Cancellation) -> Result<fs::File> {
    Err(Error::Storage)
}

impl Source for NativeSource {
    fn fetch(
        &self,
        snapshot: &Snapshot,
        name: &str,
        _now: i64,
        cancel: &Cancellation,
    ) -> Result<Observation> {
        self.read(snapshot, name, cancel, false)
    }
}
impl NativeSource {
    pub(crate) fn read(
        &self,
        snapshot: &Snapshot,
        name: &str,
        cancel: &Cancellation,
        player_only: bool,
    ) -> Result<Observation> {
        let profile = snapshot
            .config
            .profiles
            .iter()
            .find(|profile| profile.enabled && profile.name == name)
            .ok_or(Error::Observation)?;
        check(cancel)?;
        let directory = &snapshot.config.skland.auth_dir;
        security::checked_directory(directory).map_err(|_| Error::Storage)?;
        let path = directory.join(format!("{}.json", profile.name));
        let lock_path = planner_core::config::credentials::lock_path(directory, &profile.name);
        match fs::symlink_metadata(&lock_path) {
            Ok(_) => {
                planner_runtime::cache::reject_reparse(&lock_path).map_err(|_| Error::Storage)?
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(Error::Storage),
        }
        let _lock = lock_credentials(&lock_path, cancel)?;
        check(cancel)?;
        let mut auth = read_auth(&path)?;
        account_runtime()?.handle().block_on(async {
            let request = async {
                let mut client = auth
                    .full_auth(self.options.clone())
                    .await
                    .map_err(|_| Error::Authentication)?;
                // full_auth mutates only validated credentials. Persist before any later request can fail.
                auth.validate().map_err(|_| Error::Authentication)?;
                persist(&path, &auth)?;
                check(cancel)?;
                let bindings = client
                    .binding_list(Some("arknights"))
                    .await
                    .map_err(|_| Error::Observation)?;
                let binding = select(&bindings, profile)?;
                let character_name = binding.name().to_owned();
                let info = if player_only {
                    CharacterInfo {
                        name: name.to_owned(),
                        uid: binding.uid.clone(),
                        cultivate: serde_json::Value::Null,
                        player_info: client
                            .player_info(&binding.uid)
                            .await
                            .map_err(|_| Error::Observation)?,
                    }
                } else {
                    client
                        .load_character(name, binding)
                        .await
                        .map_err(|_| Error::Observation)?
                };
                let store_ts = info
                    .player_info
                    .get("status")
                    .and_then(|status| status.get("storeTs"))
                    .and_then(|value| value.as_i64())
                    .filter(|value| *value > 0)
                    .ok_or(Error::Observation)?;
                check(cancel)?;
                Ok(Observation {
                    profile: name.into(),
                    character_name,
                    fetched_at: self.options.clock.now(),
                    store_ts,
                    info,
                })
            };
            tokio::select! {
                result = tokio::time::timeout(Duration::from_secs(180), request) => result.map_err(|_| Error::Authentication)?,
                _ = cancel.cancelled() => Err(Error::Cancelled),
            }
        })
    }
}
fn select<'a>(bindings: &'a [Binding], profile: &Profile) -> Result<&'a Binding> {
    let mut official =
        bindings
            .iter()
            .filter(|binding| match binding.fields.get("channelMasterId") {
                Some(id) => id.as_str() == Some("1") || id.as_u64() == Some(1),
                None => {
                    binding
                        .fields
                        .get("channelName")
                        .and_then(serde_json::Value::as_str)
                        == Some("官服")
                }
            });
    if let Some(name) = &profile.character_name {
        let key = planner_runtime::mumu::name_key(name);
        let mut matches =
            official.filter(|binding| planner_runtime::mumu::name_key(binding.name()) == key);
        let binding = matches.next().ok_or(Error::NoOfficialBinding)?;
        if matches.next().is_some() {
            return Err(Error::AmbiguousCharacter);
        }
        Ok(binding)
    } else {
        official.next().ok_or(Error::NoOfficialBinding)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[cfg(windows)]
    #[test]
    fn only_shared_devices_require_a_distinguishable_saved_phone() {
        let root = tempfile::tempdir().unwrap();
        let cancel = Cancellation::new();
        let mut profile: Profile = serde_json::from_value(json!({"name":"a"})).unwrap();
        let lookup = |p: &Profile| switch_account_name(root.path(), p, &cancel);
        assert_eq!(lookup(&profile).unwrap(), None);
        profile.emulator_peers.push("b".into());
        let save = |name: &str, auth: serde_json::Value| {
            fs::write(root.path().join(format!("{name}.json")), auth.to_string()).unwrap();
        };
        save("a", json!({"token":"t".repeat(24)}));
        assert!(matches!(lookup(&profile), Err(Error::LoginPhoneRequired)));
        save("a", json!({"phone":"13800001111","password":"fixture"}));
        save("b", json!({"phone":"13900001111","password":"fixture"}));
        assert_eq!(lookup(&profile).unwrap().as_deref(), Some("138****1111"));
        save("b", json!({"phone":"13899991111","password":"fixture"}));
        assert!(matches!(lookup(&profile), Err(Error::AmbiguousLogin)));
    }

    #[test]
    fn character_selection_only_uses_official_bindings() {
        let bindings: Vec<Binding> = serde_json::from_value(json!([
            {"uid":"other", "nickName":"Doctor", "channelMasterId":"2"},
            {"uid":"unknown", "nickName":"Doctor"},
            {"uid":"official", "nickName":"Doctor", "channelMasterId":"1", "channelName":"官服"}
        ]))
        .unwrap();
        let mut profile: Profile = serde_json::from_value(json!({"name":"fixture"})).unwrap();
        assert_eq!(select(&bindings, &profile).unwrap().uid, "official");
        profile.character_name = Some("doctor".into());
        assert_eq!(select(&bindings, &profile).unwrap().uid, "official");
        assert!(select(&bindings[..2], &profile).is_err());
        let duplicate = [
            bindings[2].clone(),
            Binding {
                uid: "second".into(),
                ..bindings[2].clone()
            },
        ];
        assert!(select(&duplicate, &profile).is_err());
        let legacy: Vec<Binding> = serde_json::from_value(json!([
            {"uid":"other", "nickName":"Doctor", "channelMasterId":"2", "channelName":"官服"},
            {"uid":"legacy", "nickName":"Doctor", "channelName":"官服"}
        ]))
        .unwrap();
        assert_eq!(select(&legacy, &profile).unwrap().uid, "legacy");
    }
}
