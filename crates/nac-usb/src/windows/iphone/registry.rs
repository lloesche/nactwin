//! Registry keys and who may write to them: a thin layer over the registry functions. Values are
//! kept as type and bytes, so that they go back exactly as they were.

use std::io;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, LocalFree};
use windows_sys::Win32::Security::Authorization::{
    ConvertSecurityDescriptorToStringSecurityDescriptorW,
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR};
use windows_sys::Win32::Storage::FileSystem::WRITE_DAC;
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, KEY_READ, KEY_SET_VALUE, KEY_WOW64_64KEY, REG_DWORD, REG_MULTI_SZ,
    REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegDeleteValueW,
    RegFlushKey, RegGetKeySecurity, RegOpenKeyExW, RegQueryValueExW, RegSetKeySecurity,
    RegSetValueExW,
};

use super::super::devnode::{multi_string, strings, wide};

/// Longer than any value and access list read here.
const MAX_VALUE: usize = 16 * 1024;

/// A value as the registry has it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Value {
    kind: u32,
    bytes: Vec<u8>,
}

impl Value {
    pub fn number(number: u32) -> Self {
        Self { kind: REG_DWORD, bytes: number.to_le_bytes().to_vec() }
    }

    pub fn text(text: &str) -> Self {
        Self { kind: REG_SZ, bytes: to_bytes(&wide(text)) }
    }

    pub fn list(strings: &[impl AsRef<str>]) -> Self {
        Self { kind: REG_MULTI_SZ, bytes: to_bytes(&multi_string(strings)) }
    }

    pub fn as_number(&self) -> Option<u32> {
        let bytes = self.bytes.as_slice().try_into().ok()?;
        (self.kind == REG_DWORD).then(|| u32::from_le_bytes(bytes))
    }

    /// The strings of a text or a list of them.
    pub fn as_strings(&self) -> Option<Vec<String>> {
        matches!(self.kind, REG_SZ | REG_MULTI_SZ).then(|| strings(&self.bytes))
    }
}

fn to_bytes(units: &[u16]) -> Vec<u8> {
    units.iter().flat_map(|unit| unit.to_le_bytes()).collect()
}

/// A key by its path, opened anew for each access with no more rights than that needs.
#[derive(Clone)]
pub(super) struct Key {
    root: HKEY,
    path: String,
}

// SAFETY: `root` is one of the registry's predefined keys, which are constants for every thread.
unsafe impl Send for Key {}
// SAFETY: as above.
unsafe impl Sync for Key {}

/// An open key.
struct Open(HKEY);

impl Drop for Open {
    fn drop(&mut self) {
        // SAFETY: the key was opened by us and is closed only here.
        unsafe { RegCloseKey(self.0) };
    }
}

fn check(result: u32) -> io::Result<()> {
    match result {
        ERROR_SUCCESS => Ok(()),
        error => Err(io::Error::from_raw_os_error(error as i32)),
    }
}

/// `None` for what isn't there.
fn if_there<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Err(err) if err.raw_os_error() == Some(ERROR_FILE_NOT_FOUND as i32) => Ok(None),
        result => result.map(Some),
    }
}

impl Key {
    /// A key of the machine.
    pub fn machine(path: impl Into<String>) -> Self {
        Self { root: HKEY_LOCAL_MACHINE, path: path.into() }
    }

    /// A key of the user, for tests.
    #[cfg(test)]
    pub fn user(path: impl Into<String>) -> Self {
        use windows_sys::Win32::System::Registry::HKEY_CURRENT_USER;
        Self { root: HKEY_CURRENT_USER, path: path.into() }
    }

    pub fn child(&self, name: &str) -> Self {
        Self { root: self.root, path: format!(r"{}\{name}", self.path) }
    }

    fn open(&self, access: u32) -> io::Result<Open> {
        let path = wide(&self.path);
        let mut key = null_mut();
        // SAFETY: `root` is a predefined key, `path` a NUL-terminated string, `key` valid for the
        // write.
        check(unsafe {
            RegOpenKeyExW(self.root, path.as_ptr(), 0, access | KEY_WOW64_64KEY, &mut key)
        })?;
        Ok(Open(key))
    }

    /// Creates the key if it isn't there, for good.
    pub fn create(&self) -> io::Result<()> {
        let path = wide(&self.path);
        let mut key = null_mut();
        // SAFETY: as in `open`; no class, no security attributes, no disposition wanted.
        check(unsafe {
            RegCreateKeyExW(
                self.root,
                path.as_ptr(),
                0,
                null(),
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE | KEY_WOW64_64KEY,
                null(),
                &mut key,
                null_mut(),
            )
        })?;
        drop(Open(key));
        Ok(())
    }

    /// Deletes the key with all in it, if it is there.
    pub fn delete(&self) -> io::Result<()> {
        let path = wide(&self.path);
        // SAFETY: `root` is a predefined key and `path` a NUL-terminated string.
        if_there(check(unsafe { RegDeleteTreeW(self.root, path.as_ptr()) })).map(drop)
    }

    /// The value `name`; `None` if the key or the value isn't there.
    pub fn get(&self, name: &str) -> io::Result<Option<Value>> {
        let Some(key) = if_there(self.open(KEY_READ))? else { return Ok(None) };
        let name = wide(name);
        let (mut kind, mut bytes) = (0, vec![0; MAX_VALUE]);
        let mut length = bytes.len() as u32;
        // SAFETY: the key is open, `name` a NUL-terminated string, and `bytes` valid for writes of
        // `length` bytes, its size.
        let read = check(unsafe {
            RegQueryValueExW(
                key.0,
                name.as_ptr(),
                null(),
                &mut kind,
                bytes.as_mut_ptr(),
                &mut length,
            )
        });
        bytes.truncate(length as usize);
        Ok(if_there(read)?.map(|()| Value { kind, bytes }))
    }

    /// Sets the value `name`, or removes it. The key has to be there.
    pub fn set(&self, name: &str, value: Option<&Value>) -> io::Result<()> {
        let key = self.open(KEY_SET_VALUE)?;
        let name = wide(name);
        match value {
            Some(Value { kind, bytes }) => {
                let (data, length) = (bytes.as_ptr(), bytes.len() as u32);
                // SAFETY: the key is open, `name` a NUL-terminated string, and `data` valid for
                // reads of `length` bytes.
                check(unsafe { RegSetValueExW(key.0, name.as_ptr(), 0, *kind, data, length) })
            }
            // SAFETY: the key is open and `name` a NUL-terminated string.
            None => if_there(check(unsafe { RegDeleteValueW(key.0, name.as_ptr()) })).map(drop),
        }
    }

    /// Has what was written on the disk when it returns.
    pub fn flush(&self) -> io::Result<()> {
        let key = self.open(KEY_READ)?;
        // SAFETY: the key is open.
        check(unsafe { RegFlushKey(key.0) })
    }

    /// Who may do what with the key, in Windows' text form (SDDL).
    pub fn access(&self) -> io::Result<String> {
        let key = self.open(KEY_READ)?;
        // Aligned as a security descriptor has to be.
        let mut descriptor = vec![0u64; MAX_VALUE / 8];
        let mut length = size_of_val(&descriptor[..]) as u32;
        let descriptor: PSECURITY_DESCRIPTOR = descriptor.as_mut_ptr().cast();
        // SAFETY: the key is open and `descriptor` valid for writes of `length` bytes.
        check(unsafe {
            RegGetKeySecurity(key.0, DACL_SECURITY_INFORMATION, descriptor, &mut length)
        })?;
        let (mut text, mut units) = (null_mut(), 0);
        // SAFETY: `descriptor` is the one just read; `text` and `units` are valid for the write.
        let converted = unsafe {
            ConvertSecurityDescriptorToStringSecurityDescriptorW(
                descriptor,
                SDDL_REVISION_1,
                DACL_SECURITY_INFORMATION,
                &mut text,
                &mut units,
            )
        };
        if converted == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `text` has `units` units and is ours, to be freed with `LocalFree`.
        let access = unsafe {
            let access = String::from_utf16_lossy(std::slice::from_raw_parts(text, units as usize));
            LocalFree(text.cast());
            access
        };
        Ok(access.trim_end_matches('\0').to_owned())
    }

    /// Sets what [`Self::access`] tells.
    pub fn set_access(&self, access: &str) -> io::Result<()> {
        let key = self.open(WRITE_DAC)?;
        let text = wide(access);
        let mut descriptor = null_mut();
        // SAFETY: `text` is a NUL-terminated string and `descriptor` valid for the write; its size
        // isn't wanted.
        let converted = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                text.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                null_mut(),
            )
        };
        if converted == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the key is open; `descriptor` is valid, ours, and freed with `LocalFree`.
        unsafe {
            let set = check(RegSetKeySecurity(key.0, DACL_SECURITY_INFORMATION, descriptor));
            LocalFree(descriptor);
            set
        }
    }
}
