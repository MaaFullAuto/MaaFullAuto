//! Private owner-scoped control namespace and Windows shutdown signals.
use crate::Result;
use std::{fs, path::Path};
#[cfg(windows)]
pub static CONSOLE_STOP: std::sync::LazyLock<planner_runtime::cancellation::Cancellation> =
    std::sync::LazyLock::new(planner_runtime::cancellation::Cancellation::new);
pub fn checked_directory(path: &Path) -> Result<()> {
    if !path.is_absolute() {
        return Err("absolute path required".into());
    }
    fs::create_dir_all(path)?;
    planner_runtime::cache::reject_reparse(path)?;
    protect(path)?;
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        planner_runtime::cache::reject_reparse(&entry.path())?;
        if entry.file_type()?.is_dir() {
            check_tree(&entry.path())?;
        } else {
            protect(&entry.path())?;
        }
    }
    Ok(())
}
fn check_tree(path: &Path) -> Result<()> {
    planner_runtime::cache::reject_reparse(path)?;
    protect(path)?;
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        planner_runtime::cache::reject_reparse(&entry.path())?;
        if entry.file_type()?.is_dir() {
            check_tree(&entry.path())?;
        } else {
            protect(&entry.path())?;
        }
    }
    Ok(())
}
#[cfg(windows)]
mod native {
    use super::*;
    use planner_runtime::win_security::{current_process_sid, descriptor, protect_path, wide};
    use windows_sys::Win32::{
        Foundation::*,
        Security::*,
        System::{Console::*, Threading::*},
    };
    pub struct Handle(pub HANDLE);
    impl Drop for Handle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }
    fn owner_sddl(sid: &str) -> String {
        format!("D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;{sid})")
    }
    pub fn protect(path: &Path) -> Result<()> {
        let sid = current_process_sid()?;
        protect_path(
            path,
            &owner_sddl(&sid),
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
        )?;
        Ok(())
    }
    pub struct OwnerLock {
        handle: Handle,
    }
    impl OwnerLock {
        pub fn acquire() -> Result<Self> {
            Self::try_acquire()?
                .ok_or_else(|| "another daemon already owns this Windows user".into())
        }
        pub fn try_acquire() -> Result<Option<Self>> {
            Self::named("Owner", 0)
        }
        pub fn management() -> Result<Self> {
            Self::named("Management", 5000)?
                .ok_or_else(|| "another client is changing local configuration".into())
        }
        pub fn owner_handle() -> Result<Handle> {
            Self::named_handle("Owner")
        }
        fn named_handle(kind: &str) -> Result<Handle> {
            let sid = current_process_sid()?;
            let descriptor = descriptor(&owner_sddl(&sid))?;
            let attributes = SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: descriptor.as_ptr(),
                bInheritHandle: 0,
            };
            let scope = "MaaPlanner";
            #[cfg(all(debug_assertions, feature = "isolated-test-locks"))]
            let test_scope = std::env::var("MAA_PLANNER_TEST_MUTEX_SCOPE")
                .ok()
                .filter(|value| value.len() == 32 && value.bytes().all(|b| b.is_ascii_hexdigit()))
                .map(|value| format!("MaaPlanner.Test.{value}"));
            #[cfg(all(debug_assertions, feature = "isolated-test-locks"))]
            let scope = test_scope.as_deref().unwrap_or(scope);
            let name = wide(format!("Global\\{scope}.{kind}.{sid}"));
            let handle = unsafe { CreateMutexW(&attributes, 0, name.as_ptr()) };
            if handle.is_null() {
                return Err(std::io::Error::last_os_error().into());
            }
            Ok(Handle(handle))
        }
        fn named(kind: &str, timeout_ms: u32) -> Result<Option<Self>> {
            let handle = Self::named_handle(kind)?;
            match unsafe { WaitForSingleObject(handle.0, timeout_ms) } {
                WAIT_OBJECT_0 | WAIT_ABANDONED => Ok(Some(Self { handle })),
                WAIT_TIMEOUT => Ok(None),
                _ => Err(std::io::Error::last_os_error().into()),
            }
        }
    }
    impl Drop for OwnerLock {
        fn drop(&mut self) {
            unsafe {
                ReleaseMutex(self.handle.0);
            }
        }
    }
    unsafe extern "system" fn console(_event: u32) -> BOOL {
        CONSOLE_STOP.cancel();
        1
    }
    pub fn console_handler() -> Result<()> {
        CONSOLE_STOP.event()?;
        if unsafe { SetConsoleCtrlHandler(Some(console), 1) } == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(())
    }
    fn creation_time(handle: HANDLE) -> Result<String> {
        let mut creation = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let mut exit = creation;
        let mut kernel = creation;
        let mut user = creation;
        if unsafe { GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user) } == 0
        {
            return Err(std::io::Error::last_os_error().into());
        }
        let ticks = ((creation.dwHighDateTime as u64) << 32) | creation.dwLowDateTime as u64;
        let unix = ticks
            .checked_sub(116444736000000000)
            .ok_or("invalid process creation time")?;
        Ok(chrono::DateTime::from_timestamp(
            (unix / 10_000_000) as i64,
            ((unix % 10_000_000) * 100) as u32,
        )
        .ok_or("invalid process timestamp")?
        .to_rfc3339_opts(chrono::SecondsFormat::Nanos, true))
    }
    pub fn created_at(handle: &Handle) -> Result<String> {
        creation_time(handle.0)
    }
    pub fn current_started_at() -> Result<String> {
        creation_time(unsafe { GetCurrentProcess() })
    }
    pub fn pid_started_at(pid: u32) -> Result<String> {
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle.is_null() {
            return Err(std::io::Error::last_os_error().into());
        }
        let handle = Handle(handle);
        created_at(&handle)
    }
    /// A reused PID means the old generation is gone. Access/query failure is never exit evidence.
    pub fn process_alive(pid: u32, expected_creation: &str) -> Result<bool> {
        if pid == 0 {
            return Err("invalid process identity".into());
        }
        let expected = chrono::DateTime::parse_from_rfc3339(expected_creation)?;
        let handle = unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZATION_SYNCHRONIZE,
                0,
                pid,
            )
        };
        if handle.is_null() {
            let error = std::io::Error::last_os_error();
            return if error.raw_os_error() == Some(87) {
                Ok(false)
            } else {
                Err(error.into())
            };
        }
        let handle = Handle(handle);
        if chrono::DateTime::parse_from_rfc3339(&created_at(&handle)?)? != expected {
            return Ok(false);
        }
        match unsafe { WaitForSingleObject(handle.0, 0) } {
            WAIT_TIMEOUT => Ok(true),
            WAIT_OBJECT_0 => Ok(false),
            _ => Err(std::io::Error::last_os_error().into()),
        }
    }
    /// End only the persisted process instance, never a process that reused its PID.
    pub fn stop_process(pid: u32, expected_creation: &str) -> Result<bool> {
        if !process_alive(pid, expected_creation)? {
            return Ok(true);
        }
        let handle = unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE | SYNCHRONIZATION_SYNCHRONIZE,
                0,
                pid,
            )
        };
        if handle.is_null() {
            if !process_alive(pid, expected_creation)? {
                return Ok(true);
            }
            return Err(std::io::Error::last_os_error().into());
        }
        let handle = Handle(handle);
        if chrono::DateTime::parse_from_rfc3339(&created_at(&handle)?)?
            != chrono::DateTime::parse_from_rfc3339(expected_creation)?
        {
            return Ok(true);
        }
        if unsafe { TerminateProcess(handle.0, 1) } == 0
            && unsafe { WaitForSingleObject(handle.0, 0) } != WAIT_OBJECT_0
        {
            return Err(std::io::Error::last_os_error().into());
        }
        match unsafe { WaitForSingleObject(handle.0, 5000) } {
            WAIT_OBJECT_0 => Ok(true),
            WAIT_TIMEOUT => Ok(false),
            _ => Err(std::io::Error::last_os_error().into()),
        }
    }
}
#[cfg(windows)]
pub use native::*;
#[cfg(not(windows))]
pub fn protect(_path: &Path) -> Result<()> {
    Err("native Windows only".into())
}
#[cfg(not(windows))]
pub fn process_alive(_pid: u32, _expected_creation: &str) -> Result<bool> {
    Err("native Windows only".into())
}
#[cfg(not(windows))]
pub fn stop_process(_pid: u32, _expected_creation: &str) -> Result<bool> {
    Err("native Windows only".into())
}
