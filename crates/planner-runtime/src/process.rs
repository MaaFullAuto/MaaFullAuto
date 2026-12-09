//! Argument-vector subprocess execution with deadlines and bounded pipe capture.
#[cfg(windows)]
use crate::cancellation::Cancellation;
use crate::{Error, Result};
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    time::Duration,
};
#[derive(Debug, Clone)]
pub struct Invocation {
    pub executable: PathBuf,
    pub args: Vec<OsString>,
    pub timeout: Duration,
    pub max_output: usize,
}
#[derive(Debug, Clone)]
pub struct Output {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}
pub trait ProcessRunner: Send + Sync {
    fn run(&self, invocation: &Invocation) -> Result<Output>;
}
pub struct NativeRunner;
impl ProcessRunner for NativeRunner {
    fn run(&self, invocation: &Invocation) -> Result<Output> {
        native_run(invocation)
    }
}

#[cfg(not(windows))]
fn native_run(_invocation: &Invocation) -> Result<Output> {
    Err(Error::Runtime("native Windows required".into()))
}

#[cfg(windows)]
fn native_run(invocation: &Invocation) -> Result<Output> {
    use std::{
        io::Read,
        os::windows::io::AsRawHandle,
        process::{Command, Stdio},
        sync::Arc,
        time::Instant,
    };
    let mut cmd = Command::new(&invocation.executable);
    cmd.args(&invocation.args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    let exceeded = Arc::new(Cancellation::new());
    let event = exceeded.event()?;
    let mut child = cmd.spawn()?;
    fn drain(
        mut pipe: impl Read + Send + 'static,
        limit: usize,
        exceeded: Arc<Cancellation>,
    ) -> std::sync::mpsc::Receiver<std::io::Result<Vec<u8>>> {
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let result = (|| {
                let mut bytes = Vec::new();
                let mut block = [0; 8192];
                loop {
                    let n = pipe.read(&mut block)?;
                    if n == 0 {
                        break;
                    }
                    if bytes.len() + n > limit {
                        exceeded.cancel();
                    } else {
                        bytes.extend_from_slice(&block[..n]);
                    }
                }
                Ok(bytes)
            })();
            let _ = sender.send(result);
        });
        receiver
    }
    let stdout = drain(
        child.stdout.take().unwrap(),
        invocation.max_output,
        exceeded.clone(),
    );
    let stderr = drain(
        child.stderr.take().unwrap(),
        invocation.max_output,
        exceeded.clone(),
    );
    let start = Instant::now();
    let waiting = wait_handles(
        &[child.as_raw_handle().cast(), event.handle()],
        Some(invocation.timeout),
    );
    let reason = match waiting {
        Ok(Some(0)) => None,
        Ok(Some(_)) => Some(Error::Runtime("process output limit exceeded".into())),
        Ok(None) => Some(Error::Runtime("process deadline exceeded".into())),
        Err(error) => Some(error.into()),
    };
    if let Some(error) = reason {
        let _ = child.kill();
        let _ = child.wait();
        return Err(error);
    }
    let status = child.wait()?;
    if !status.success() {
        return Err(Error::Runtime(format!("process exited with {status}")));
    }
    let stdout = stdout
        .recv_timeout(invocation.timeout.saturating_sub(start.elapsed()))
        .map_err(|_| {
            Error::Runtime("stdout pipe did not close before process deadline".into())
        })??;
    let stderr = stderr
        .recv_timeout(invocation.timeout.saturating_sub(start.elapsed()))
        .map_err(|_| {
            Error::Runtime("stderr pipe did not close before process deadline".into())
        })??;
    if exceeded.is_cancelled() {
        return Err(Error::Runtime("process output limit exceeded".into()));
    }
    Ok(Output { stdout, stderr })
}
pub fn invocation(executable: &Path, args: &[&str], timeout: Duration) -> Invocation {
    Invocation {
        executable: executable.into(),
        args: args.iter().map(OsString::from).collect(),
        timeout,
        max_output: 4 * 1024 * 1024,
    }
}

/// A manual-reset event for wait sets that include native Windows handles.
#[cfg(windows)]
pub struct WaitEvent(std::os::windows::io::OwnedHandle);

#[cfg(windows)]
impl WaitEvent {
    pub fn new() -> std::io::Result<Self> {
        Self::create(true)
    }

    pub fn auto_reset() -> std::io::Result<Self> {
        Self::create(false)
    }

    fn create(manual: bool) -> std::io::Result<Self> {
        use std::os::windows::io::FromRawHandle;
        use windows_sys::Win32::System::Threading::CreateEventW;
        let handle = unsafe { CreateEventW(std::ptr::null(), manual.into(), 0, std::ptr::null()) };
        if handle.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Self(unsafe {
            std::os::windows::io::OwnedHandle::from_raw_handle(handle.cast())
        }))
    }

    pub(crate) fn signal(&self) {
        unsafe { windows_sys::Win32::System::Threading::SetEvent(self.handle()) };
    }

    pub fn handle(&self) -> windows_sys::Win32::Foundation::HANDLE {
        use std::os::windows::io::AsRawHandle;
        self.0.as_raw_handle().cast()
    }
}

/// Directory notifications wake readers that revalidate an atomically published file.
#[cfg(windows)]
pub struct DirectoryChanges(std::os::windows::io::RawHandle);

#[cfg(windows)]
impl DirectoryChanges {
    pub fn watch(path: &Path, recursive: bool, content: bool) -> std::io::Result<Self> {
        use crate::win_security::wide;
        use windows_sys::Win32::{
            Foundation::INVALID_HANDLE_VALUE,
            Storage::FileSystem::{
                FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME,
                FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE,
                FindFirstChangeNotificationW,
            },
        };
        let name = wide(path);
        let mut filter = FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_DIR_NAME;
        if content {
            filter |= FILE_NOTIFY_CHANGE_LAST_WRITE | FILE_NOTIFY_CHANGE_SIZE;
        }
        let handle =
            unsafe { FindFirstChangeNotificationW(name.as_ptr(), recursive.into(), filter) };
        if handle == INVALID_HANDLE_VALUE {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Self(handle))
    }

    pub fn watch_ancestor(path: &Path) -> std::io::Result<Self> {
        let directory = path
            .ancestors()
            .find(|parent| parent.is_dir())
            .ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "publication directory unavailable",
                )
            })?;
        Self::watch(directory, directory != path, false)
    }

    pub fn handle(&self) -> std::os::windows::io::RawHandle {
        self.0
    }

    pub fn rearm(&self) -> std::io::Result<()> {
        use windows_sys::Win32::Storage::FileSystem::FindNextChangeNotification;
        if unsafe { FindNextChangeNotification(self.0) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }
}

#[cfg(windows)]
impl Drop for DirectoryChanges {
    fn drop(&mut self) {
        unsafe { windows_sys::Win32::Storage::FileSystem::FindCloseChangeNotification(self.0) };
    }
}

/// Wait for the first signaled handle. Each handle must stay open for this call.
#[cfg(windows)]
pub fn wait_handles(
    handles: &[std::os::windows::io::RawHandle],
    timeout: Option<Duration>,
) -> std::io::Result<Option<usize>> {
    use windows_sys::Win32::{
        Foundation::{WAIT_ABANDONED_0, WAIT_OBJECT_0, WAIT_TIMEOUT},
        System::Threading::{INFINITE, WaitForMultipleObjects},
    };
    let ms = timeout.map_or(INFINITE, |duration| {
        duration
            .as_nanos()
            .div_ceil(1_000_000)
            .min((INFINITE - 1) as u128) as u32
    });
    match unsafe { WaitForMultipleObjects(handles.len() as u32, handles.as_ptr().cast(), 0, ms) } {
        WAIT_TIMEOUT => Ok(None),
        value if value.wrapping_sub(WAIT_OBJECT_0) < handles.len() as u32 => {
            Ok(Some(value.wrapping_sub(WAIT_OBJECT_0) as usize))
        }
        value if value.wrapping_sub(WAIT_ABANDONED_0) < handles.len() as u32 => {
            Ok(Some(value.wrapping_sub(WAIT_ABANDONED_0) as usize))
        }
        _ => Err(std::io::Error::last_os_error()),
    }
}

/// Kill-on-close ownership for a worker and descendants created by that worker.
#[cfg(windows)]
pub struct ProcessJob(windows_sys::Win32::Foundation::HANDLE);
#[cfg(windows)]
impl ProcessJob {
    pub fn assign(child: &std::process::Child) -> Result<Self> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::{Foundation::CloseHandle, System::JobObjects::*};
        let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if handle.is_null() {
            return Err(std::io::Error::last_os_error().into());
        }
        let result = (|| {
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            if unsafe {
                SetInformationJobObject(
                    handle,
                    JobObjectExtendedLimitInformation,
                    &limits as *const _ as *const std::ffi::c_void,
                    std::mem::size_of_val(&limits) as u32,
                )
            } == 0
                || unsafe { AssignProcessToJobObject(handle, child.as_raw_handle() as _) } == 0
            {
                return Err(std::io::Error::last_os_error().into());
            }
            Ok(Self(handle))
        })();
        if result.is_err() {
            unsafe {
                CloseHandle(handle);
            }
        }
        result
    }
}
#[cfg(windows)]
impl Drop for ProcessJob {
    fn drop(&mut self) {
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(self.0);
        }
    }
}
