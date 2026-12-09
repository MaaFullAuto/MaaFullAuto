//! Win32 SID, security descriptor, and protected file/directory primitives.
use std::{
    ffi::OsStr,
    io,
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::Path,
    ptr::null_mut,
};
use windows_sys::Win32::{
    Foundation::{HANDLE, HLOCAL, LocalFree},
    Security::{
        Authorization::{
            ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
            SDDL_REVISION_1,
        },
        GetTokenInformation, PSID, SECURITY_ATTRIBUTES, SetFileSecurityW, TOKEN_QUERY, TOKEN_USER,
        TokenUser,
    },
    Storage::FileSystem::CreateDirectoryW,
    System::Threading::{GetCurrentProcess, OpenProcessToken},
};

pub fn wide(value: impl AsRef<OsStr>) -> Vec<u16> {
    value.as_ref().encode_wide().chain(Some(0)).collect()
}

/// Decode a null-terminated UTF-16 string, treating a null pointer as empty.
///
/// # Safety
/// A non-null pointer must be aligned and readable through the terminator within one allocation.
pub unsafe fn read_wide(pointer: *const u16) -> String {
    if pointer.is_null() {
        return String::new();
    }
    let mut length = 0;
    unsafe {
        while *pointer.add(length) != 0 {
            length += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(pointer, length))
    }
}

/// Owns a Win32 allocation that must be released with `LocalFree`.
pub struct Local(HLOCAL);

impl Local {
    /// Take ownership of an allocation returned by Win32.
    ///
    /// # Safety
    /// The pointer must be null or an owned allocation that `LocalFree` can release exactly once.
    pub unsafe fn from_raw(pointer: HLOCAL) -> Self {
        Self(pointer)
    }

    pub fn as_ptr(&self) -> HLOCAL {
        self.0
    }

    /// Apply this descriptor to a file or directory.
    ///
    /// # Safety
    /// The allocation must contain a valid security descriptor for the requested `security_info`.
    pub unsafe fn set_path_security(&self, path: &Path, security_info: u32) -> io::Result<()> {
        let path = wide(path);
        if unsafe { SetFileSecurityW(path.as_ptr(), security_info, self.as_ptr()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

impl Drop for Local {
    fn drop(&mut self) {
        unsafe { LocalFree(self.0) };
    }
}

pub fn descriptor(sddl: &str) -> io::Result<Local> {
    let sddl = wide(sddl);
    let mut pointer = null_mut();
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut pointer,
            null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(Local(pointer))
}

/// Format a SID as its canonical string representation.
///
/// # Safety
/// `sid` must point to a readable, valid Win32 SID for the duration of the call.
pub unsafe fn sid_string(sid: PSID) -> io::Result<String> {
    let mut pointer = null_mut();
    if unsafe { ConvertSidToStringSidW(sid, &mut pointer) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let allocation = Local(pointer.cast());
    Ok(unsafe { read_wide(allocation.as_ptr().cast()) })
}

pub fn token_sid(token: HANDLE) -> io::Result<String> {
    token_sid_with(token, |_, source| source)
}

/// Read a token SID with separate error context for querying and formatting it.
#[allow(clippy::not_unsafe_ptr_arg_deref)] // Win32 validates the opaque kernel handle.
pub fn token_sid_with<Failure>(
    token: HANDLE,
    wrap: impl FnOnce(&'static str, io::Error) -> Failure,
) -> Result<String, Failure> {
    let mut size = 0;
    unsafe { GetTokenInformation(token, TokenUser, null_mut(), 0, &mut size) };
    // usize storage guarantees TOKEN_USER alignment on Windows.
    let mut data = vec![0usize; (size as usize).div_ceil(size_of::<usize>())];
    if unsafe { GetTokenInformation(token, TokenUser, data.as_mut_ptr().cast(), size, &mut size) }
        == 0
    {
        return Err(wrap("read token user", io::Error::last_os_error()));
    }
    unsafe {
        let user = &*data.as_ptr().cast::<TOKEN_USER>();
        sid_string(user.User.Sid).map_err(|source| wrap("format SID", source))
    }
}

pub fn current_process_sid() -> io::Result<String> {
    let mut token = null_mut();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    token_sid(token.as_raw_handle())
}

pub fn protect_path(path: &Path, sddl: &str, security_info: u32) -> io::Result<()> {
    let descriptor = descriptor(sddl)?;
    unsafe { descriptor.set_path_security(path, security_info) }
}

pub fn create_private_directory(path: &Path, sddl: &str) -> io::Result<()> {
    let descriptor = descriptor(sddl)?;
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor.as_ptr(),
        bInheritHandle: 0,
    };
    let path = wide(path);
    if unsafe { CreateDirectoryW(path.as_ptr(), &attributes) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
