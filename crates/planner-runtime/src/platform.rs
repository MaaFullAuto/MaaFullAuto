//! Host platform interface and target metadata.
//!
//! Callers in daemon/runtime talk to `current_host()` (`HostPlatform`) instead of
//! scattering OS-specific calls (`explorer.exe`, library extensions, asset names)
//! across business modules.
use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PlatformTarget {
    WindowsX64,
    LinuxX64,
    MacosArm64,
    MacosX64,
    Unsupported,
}

impl PlatformTarget {
    /// Expected MaaCore dynamic library filename on this target.
    pub const fn core_library_filename(self) -> &'static str {
        match self {
            Self::WindowsX64 => "MaaCore.dll",
            Self::LinuxX64 => "libMaaCore.so",
            Self::MacosArm64 | Self::MacosX64 => "libMaaCore.dylib",
            Self::Unsupported => "MaaCore.dll",
        }
    }

    /// Expected executable suffix on this target (`".exe"` on Windows, `""` on Unix).
    pub const fn executable_suffix(self) -> &'static str {
        match self {
            Self::WindowsX64 => ".exe",
            Self::LinuxX64 | Self::MacosArm64 | Self::MacosX64 | Self::Unsupported => "",
        }
    }

    /// Expected official MaaAssistantArknights release asset suffix on this target.
    pub const fn official_core_asset_suffix(self) -> &'static str {
        match self {
            Self::WindowsX64 => "-win-x64.zip",
            Self::LinuxX64 => "-linux-x86_64.tar.gz",
            Self::MacosArm64 => "-macos-arm64.tar.gz",
            Self::MacosX64 => "-macos-x86_64.tar.gz",
            Self::Unsupported => "-win-x64.zip",
        }
    }

    /// Expected `MaaFullAuto/MaaCore-Patches` release asset name on this target.
    pub const fn patched_core_asset_name(self) -> &'static str {
        match self {
            Self::WindowsX64 => "MaaCore-custom-win-x64.zip",
            Self::LinuxX64 => "MaaCore-custom-linux-x64.tar.gz",
            Self::MacosArm64 => "MaaCore-custom-macos-arm64.tar.gz",
            Self::MacosX64 => "MaaCore-custom-macos-x64.tar.gz",
            Self::Unsupported => "MaaCore-custom-win-x64.zip",
        }
    }

    /// Stable key used to index platform-specific bundled tools (e.g. `tools.lock.json`).
    pub const fn tool_platform_key(self) -> &'static str {
        match self {
            Self::WindowsX64 => "windows-x64",
            Self::LinuxX64 => "linux-x64",
            Self::MacosArm64 => "macos-arm64",
            Self::MacosX64 => "macos-x64",
            Self::Unsupported => "unsupported",
        }
    }
}

/// Compile-time target of the current binary.
pub const fn current_target() -> PlatformTarget {
    if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        PlatformTarget::WindowsX64
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        PlatformTarget::LinuxX64
    } else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        PlatformTarget::MacosArm64
    } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
        PlatformTarget::MacosX64
    } else {
        PlatformTarget::Unsupported
    }
}

/// Polymorphic host OS interface implemented per platform.
pub trait HostPlatform: Send + Sync {
    fn target(&self) -> PlatformTarget;

    fn core_library_filename(&self) -> &'static str {
        self.target().core_library_filename()
    }

    fn executable_name(&self, stem: &str) -> String {
        format!("{stem}{}", self.target().executable_suffix())
    }

    /// Highlights a validated local file in the host desktop file manager.
    fn reveal_in_file_manager(&self, path: &Path) -> Result<()>;
}

#[cfg(windows)]
struct WindowsHost;

#[cfg(windows)]
impl HostPlatform for WindowsHost {
    fn target(&self) -> PlatformTarget {
        current_target()
    }

    fn reveal_in_file_manager(&self, path: &Path) -> Result<()> {
        use windows_sys::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};
        let path_str = path
            .to_str()
            .ok_or_else(|| Error::Invalid("non-UTF8 path".into()))?;
        let windows = std::env::var("WINDIR")
            .map_err(|_| Error::Runtime("WINDIR environment variable is unavailable".into()))?;
        let explorer = format!(r"{windows}\explorer.exe");
        let args = format!("/select,\"{path_str}\"");
        let wide = |value: &str| value.encode_utf16().chain(Some(0)).collect::<Vec<_>>();
        let target_w = wide(&explorer);
        let args_w = wide(&args);
        // SAFETY: UTF-16 buffers are NUL-terminated and live throughout the call.
        let result = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                std::ptr::null(),
                target_w.as_ptr(),
                args_w.as_ptr(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            )
        };
        if result as isize <= 32 {
            return Err(Error::Runtime(
                "host file manager could not open target".into(),
            ));
        }
        Ok(())
    }
}

#[cfg(not(windows))]
struct UnixHost;

#[cfg(not(windows))]
impl HostPlatform for UnixHost {
    fn target(&self) -> PlatformTarget {
        current_target()
    }

    fn reveal_in_file_manager(&self, _path: &Path) -> Result<()> {
        Err(Error::Invalid(
            "revealing files in a desktop file manager is not supported on this platform".into(),
        ))
    }
}

/// Returns the active host platform implementation for the compiled OS.
pub fn current_host() -> &'static dyn HostPlatform {
    #[cfg(windows)]
    {
        static HOST: WindowsHost = WindowsHost;
        &HOST
    }
    #[cfg(not(windows))]
    {
        static HOST: UnixHost = UnixHost;
        &HOST
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_metadata_and_host_interface_are_consistent() {
        assert_eq!(
            PlatformTarget::WindowsX64.core_library_filename(),
            "MaaCore.dll"
        );
        assert_eq!(
            PlatformTarget::WindowsX64.patched_core_asset_name(),
            "MaaCore-custom-win-x64.zip"
        );
        assert_eq!(
            PlatformTarget::LinuxX64.core_library_filename(),
            "libMaaCore.so"
        );
        assert_eq!(
            PlatformTarget::MacosArm64.core_library_filename(),
            "libMaaCore.dylib"
        );
        let host = current_host();
        assert_eq!(host.target(), current_target());
        assert_eq!(
            host.core_library_filename(),
            current_target().core_library_filename()
        );
    }
}
