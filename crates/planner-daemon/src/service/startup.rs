//! The current user's Run entry starts the daemon with the selected workspace.
use super::{Error, Result, quote_argument};
use std::{path::Path, ptr::null_mut};
use windows_sys::Win32::{
    Foundation::{ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_SUCCESS},
    System::Registry::*,
};

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE: &str = "MAA Full Auto";
const MAX_COMMAND_LENGTH: usize = 260;

pub struct Status {
    pub enabled: bool,
    pub writable: bool,
}

fn command(executable: &Path, config: &Path, state: &Path) -> Result<String> {
    let path = |path: &Path| -> Result<String> {
        let value = path
            .to_str()
            .filter(|value| path.is_absolute() && !value.contains('\0'))
            .ok_or_else(|| Error::Invalid("登录自启路径必须为有效的绝对路径。".into()))?;
        Ok(quote_argument(value))
    };
    Ok(format!(
        "{} start --config {} --state-dir {}",
        path(executable)?,
        path(config)?,
        path(state)?
    ))
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(Some(0)).collect()
}

fn registry_result(code: u32) -> Result<()> {
    if code == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(std::io::Error::from_raw_os_error(code as i32).into())
    }
}

fn read() -> Result<Option<String>> {
    let (key, name) = (wide(RUN_KEY), wide(RUN_VALUE));
    let mut value = [0u16; MAX_COMMAND_LENGTH + 1];
    let mut bytes = size_of_val(&value) as u32;
    match unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_SZ,
            null_mut(),
            value.as_mut_ptr().cast(),
            &mut bytes,
        )
    } {
        ERROR_FILE_NOT_FOUND => Ok(None),
        // An oversized entry cannot match a command written by this library.
        ERROR_MORE_DATA => Ok(Some(String::new())),
        code => {
            registry_result(code)?;
            let end = value
                .iter()
                .position(|&unit| unit == 0)
                .unwrap_or(value.len());
            Ok(Some(String::from_utf16_lossy(&value[..end])))
        }
    }
}

fn status(executable: &Path, expected: &str, current: Option<&str>) -> Status {
    let enabled = current == Some(expected);
    let writable = enabled
        || (current.is_none()
            && executable.is_file()
            && expected.encode_utf16().count() <= MAX_COMMAND_LENGTH);
    Status { enabled, writable }
}

pub fn get(executable: &Path, config: &Path, state: &Path) -> Result<Status> {
    let expected = command(executable, config, state)?;
    Ok(status(executable, &expected, read()?.as_deref()))
}

pub fn set(executable: &Path, config: &Path, state: &Path, enabled: bool) -> Result<Status> {
    let expected = command(executable, config, state)?;
    let before = status(executable, &expected, read()?.as_deref());
    if before.enabled == enabled {
        return Ok(before);
    }
    if !before.writable {
        return Err(Error::Conflict(
            "当前安装或工作区无法修改登录自启设置。".into(),
        ));
    }

    let (key, name) = (wide(RUN_KEY), wide(RUN_VALUE));
    if enabled {
        let value = wide(&expected);
        registry_result(unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                name.as_ptr(),
                REG_SZ,
                value.as_ptr().cast(),
                (value.len() * size_of::<u16>()) as u32,
            )
        })?;
    } else {
        let code = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr()) };
        if code != ERROR_FILE_NOT_FOUND {
            registry_result(code)?;
        }
    }
    Ok(status(executable, &expected, read()?.as_deref()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_command_quotes_workspace_paths_and_preserves_another_workspace() {
        let executable = std::env::current_exe().unwrap();
        let config = Path::new(r"C:\Planner Data\配置.toml");
        let state = Path::new(r"C:\Planner Data\state");
        let expected = command(&executable, config, state).unwrap();
        assert!(expected.ends_with(
            r#" start --config "C:\Planner Data\配置.toml" --state-dir "C:\Planner Data\state""#
        ));

        let other = command(&executable, config, Path::new(r"C:\Other")).unwrap();
        let foreign = status(&executable, &expected, Some(&other));
        assert!(!foreign.enabled);
        assert!(!foreign.writable);

        let owned = status(&executable, &expected, Some(&expected));
        assert!(owned.enabled);
        assert!(owned.writable);
    }
}
