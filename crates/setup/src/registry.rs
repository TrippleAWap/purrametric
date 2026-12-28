//! The part of the registry that is the same for all users, opened with no more rights than
//! needed. Asking for more fails on the audio devices' keys, even for administrators.

use std::fmt;

use windows::Wdk::System::Registry::NtDeleteKey;
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_NO_MORE_ITEMS,
    HANDLE, LUID, WIN32_ERROR,
};
use windows::Win32::Security::{
    AdjustTokenPrivileges, LUID_AND_ATTRIBUTES, LookupPrivilegeValueW, SE_BACKUP_NAME,
    SE_PRIVILEGE_ENABLED, SE_RESTORE_NAME, TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, KEY_ENUMERATE_SUB_KEYS, KEY_QUERY_VALUE, KEY_READ, KEY_SET_VALUE,
    KEY_WOW64_64KEY, KEY_WRITE, REG_DWORD, REG_EXPAND_SZ, REG_MULTI_SZ, REG_NONE,
    REG_OPEN_CREATE_OPTIONS, REG_OPTION_BACKUP_RESTORE, REG_OPTION_NON_VOLATILE, REG_SAM_FLAGS,
    REG_SZ, REG_VALUE_TYPE, RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegDeleteValueW,
    RegEnumKeyExW, RegEnumValueW, RegOpenKeyExW, RegSetValueExW,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::core::{HSTRING, PCWSTR, PWSTR, Result};

const DELETE: REG_SAM_FLAGS = REG_SAM_FLAGS(0x0001_0000);
const MAX_KEY_NAME: usize = 256;
const MAX_VALUE_NAME: usize = 16_384;

/// What a value holds, byte for byte.
#[derive(Clone, PartialEq, Eq)]
pub struct Value {
    kind: REG_VALUE_TYPE,
    bytes: Vec<u8>,
}

impl fmt::Debug for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(text) = self.as_text() {
            write!(f, "{text:?}")
        } else if let Some(list) = self.as_list() {
            write!(f, "{list:?}")
        } else {
            write!(f, "type {} {:?}", self.kind.0, self.bytes)
        }
    }
}

impl Value {
    /// Stands for "there was no value" where that has to be written down.
    pub const NOTHING: Value = Value {
        kind: REG_NONE,
        bytes: Vec::new(),
    };

    pub fn text(text: &str) -> Value {
        Value {
            kind: REG_SZ,
            bytes: to_bytes(text.encode_utf16().chain([0])),
        }
    }

    pub fn list<T: AsRef<str>>(items: &[T]) -> Value {
        let units = (items.iter()).flat_map(|item| item.as_ref().encode_utf16().chain([0]));
        Value {
            kind: REG_MULTI_SZ,
            bytes: to_bytes(units.chain([0])),
        }
    }

    pub fn number(number: u32) -> Value {
        Value {
            kind: REG_DWORD,
            bytes: number.to_le_bytes().to_vec(),
        }
    }

    pub fn as_text(&self) -> Option<String> {
        let is_text = [REG_SZ, REG_EXPAND_SZ].contains(&self.kind);
        is_text.then(|| {
            let units: Vec<u16> = self.units().take_while(|unit| *unit != 0).collect();
            String::from_utf16_lossy(&units)
        })
    }

    pub fn as_list(&self) -> Option<Vec<String>> {
        (self.kind == REG_MULTI_SZ).then(|| {
            let units: Vec<u16> = self.units().collect();
            (units.split(|unit| *unit == 0))
                .filter(|item| !item.is_empty())
                .map(String::from_utf16_lossy)
                .collect()
        })
    }

    pub fn as_number(&self) -> Option<u32> {
        let bytes = self.bytes.as_slice().try_into().ok()?;
        (self.kind == REG_DWORD).then(|| u32::from_le_bytes(bytes))
    }

    fn units(&self) -> impl Iterator<Item = u16> {
        let (pairs, _) = self.bytes.as_chunks::<2>();
        pairs.iter().map(|pair| u16::from_le_bytes(*pair))
    }
}

fn to_bytes(units: impl Iterator<Item = u16>) -> Vec<u8> {
    units.flat_map(u16::to_le_bytes).collect()
}

/// The values of a key. Upper and lower case are the same in their names.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Values(Vec<(String, Value)>);

impl Values {
    pub fn get(&self, name: &str) -> Option<&Value> {
        let found = self
            .0
            .iter()
            .find(|(own, _)| own.eq_ignore_ascii_case(name));
        found.map(|(_, value)| value)
    }

    pub fn set(&mut self, name: &str, value: Value) {
        let found = (self.0.iter_mut()).find(|(own, _)| own.eq_ignore_ascii_case(name));
        match found {
            Some((_, old)) => *old = value,
            None => self.0.push((name.to_owned(), value)),
        }
    }

    pub fn remove(&mut self, name: &str) {
        self.0.retain(|(own, _)| !own.eq_ignore_ascii_case(name));
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &Value)> {
        (self.0.iter()).map(|(name, value)| (name.as_str(), value))
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// An open key.
pub struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: the key is open and closed once. Nothing depends on the result.
        let _ = unsafe { RegCloseKey(self.0) };
    }
}

impl Key {
    /// `None` when there is no such key.
    pub fn open(path: &str) -> Result<Option<Key>> {
        match open(path, KEY_READ) {
            Ok(key) => Ok(Some(key)),
            Err(ERROR_FILE_NOT_FOUND) => Ok(None),
            Err(problem) => Err(problem.into()),
        }
    }

    /// For keys of our own.
    pub fn create(path: &str) -> Result<Key> {
        Ok(create(path, REG_OPTION_NON_VOLATILE, KEY_READ | KEY_WRITE)?)
    }

    /// For changing values of keys that belong to Windows. A missing one is made.
    pub fn open_for_values(path: &str) -> Result<Key> {
        let rights = KEY_QUERY_VALUE | KEY_SET_VALUE;
        match open(path, rights) {
            Err(ERROR_FILE_NOT_FOUND) => match create(path, REG_OPTION_NON_VOLATILE, rights) {
                Err(ERROR_ACCESS_DENIED) => open_as_backup_tool(path),
                other => Ok(other?),
            },
            Err(ERROR_ACCESS_DENIED) => open_as_backup_tool(path),
            other => Ok(other?),
        }
    }

    pub fn values(&self) -> Result<Values> {
        let mut values = Vec::new();
        let mut name = vec![0u16; MAX_VALUE_NAME];
        let mut bytes = vec![0u8; 1024];
        loop {
            let (mut name_len, mut byte_len) = (name.len() as u32, bytes.len() as u32);
            let mut kind = 0;
            // SAFETY: both buffers are as long as the lengths say.
            let result = unsafe {
                RegEnumValueW(
                    self.0,
                    values.len() as u32,
                    Some(PWSTR(name.as_mut_ptr())),
                    &mut name_len,
                    None,
                    Some(&mut kind),
                    Some(bytes.as_mut_ptr()),
                    Some(&mut byte_len),
                )
            };
            match result {
                ERROR_NO_MORE_ITEMS => return Ok(Values(values)),
                ERROR_MORE_DATA => bytes.resize((byte_len as usize).max(bytes.len() * 2), 0),
                other => {
                    other.ok()?;
                    let name = String::from_utf16_lossy(&name[..name_len as usize]);
                    let value = Value {
                        kind: REG_VALUE_TYPE(kind),
                        bytes: bytes[..byte_len as usize].to_vec(),
                    };
                    values.push((name, value));
                }
            }
        }
    }

    pub fn subkeys(&self) -> Result<Vec<String>> {
        let mut names = Vec::new();
        let mut name = [0u16; MAX_KEY_NAME];
        loop {
            let mut len = name.len() as u32;
            // SAFETY: the buffer is as long as `len` says.
            let result = unsafe {
                let name = Some(PWSTR(name.as_mut_ptr()));
                RegEnumKeyExW(
                    self.0,
                    names.len() as u32,
                    name,
                    &mut len,
                    None,
                    None,
                    None,
                    None,
                )
            };
            if result == ERROR_NO_MORE_ITEMS {
                return Ok(names);
            }
            result.ok()?;
            names.push(String::from_utf16_lossy(&name[..len as usize]));
        }
    }

    pub fn set(&self, name: &str, value: &Value) -> Result<()> {
        let name = HSTRING::from(name);
        // SAFETY: an open key and valid data.
        unsafe { RegSetValueExW(self.0, &name, None, value.kind, Some(&value.bytes)) }.ok()
    }

    /// Fine when there is no such value.
    pub fn remove(&self, name: &str) -> Result<()> {
        // SAFETY: an open key and a valid name.
        match unsafe { RegDeleteValueW(self.0, &HSTRING::from(name)) } {
            ERROR_FILE_NOT_FOUND => Ok(()),
            other => other.ok(),
        }
    }
}

/// Deletes a key that has no keys inside, also where only Windows itself is meant to.
pub fn delete_key(path: &str) -> Result<()> {
    let key = match open(path, DELETE) {
        Err(ERROR_FILE_NOT_FOUND) => return Ok(()),
        Err(ERROR_ACCESS_DENIED) => open_as_backup_tool(path)?,
        other => other?,
    };
    // SAFETY: an open key with the right to delete it. It is closed afterwards as usual.
    unsafe { NtDeleteKey(HANDLE(key.0.0)) }.ok()
}

/// Deletes a key of our own with everything in it.
pub fn delete_tree(path: &str) -> Result<()> {
    // SAFETY: a predefined key and a valid path.
    match unsafe { RegDeleteTreeW(HKEY_LOCAL_MACHINE, &HSTRING::from(path)) } {
        ERROR_FILE_NOT_FOUND => Ok(()),
        other => other.ok(),
    }
}

fn open(path: &str, rights: REG_SAM_FLAGS) -> std::result::Result<Key, WIN32_ERROR> {
    let mut key = HKEY::default();
    let path = HSTRING::from(path);
    let rights = rights | KEY_WOW64_64KEY;
    // SAFETY: valid pointers for the call.
    let result = unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, &path, None, rights, &mut key) };
    opened(result, key)
}

fn create(
    path: &str,
    options: REG_OPEN_CREATE_OPTIONS,
    rights: REG_SAM_FLAGS,
) -> std::result::Result<Key, WIN32_ERROR> {
    let mut key = HKEY::default();
    // SAFETY: valid pointers for the call.
    let result = unsafe {
        RegCreateKeyExW(
            HKEY_LOCAL_MACHINE,
            &HSTRING::from(path),
            None,
            PCWSTR::null(),
            options,
            rights | KEY_WOW64_64KEY,
            None,
            &mut key,
            None,
        )
    };
    opened(result, key)
}

fn opened(result: WIN32_ERROR, key: HKEY) -> std::result::Result<Key, WIN32_ERROR> {
    if result.is_ok() {
        Ok(Key(key))
    } else {
        Err(result)
    }
}

/// Administrators may not add keys to audio devices, but as a backup tool they can. Unlike taking
/// ownership, this leaves everybody's rights as they are.
fn open_as_backup_tool(path: &str) -> Result<Key> {
    enable_privilege(SE_RESTORE_NAME)?;
    enable_privilege(SE_BACKUP_NAME)?;
    let rights = KEY_QUERY_VALUE | KEY_SET_VALUE | KEY_ENUMERATE_SUB_KEYS;
    Ok(create(path, REG_OPTION_BACKUP_RESTORE, rights)?)
}

/// Turns on something administrators are allowed, for as long as this process lives.
pub fn enable_privilege(name: PCWSTR) -> Result<()> {
    let mut token = HANDLE::default();
    let mut luid = LUID::default();
    // SAFETY: valid pointers for each call, and the token is closed once.
    unsafe {
        LookupPrivilegeValueW(None, name, &mut luid)?;
        OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES, &mut token)?;
        let wanted = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            Privileges: [LUID_AND_ATTRIBUTES {
                Luid: luid,
                Attributes: SE_PRIVILEGE_ENABLED,
            }],
        };
        let result = AdjustTokenPrivileges(token, false, Some(&wanted), 0, None, None);
        let _ = CloseHandle(token);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_keep_what_they_hold() {
        assert_eq!(Value::text("{a}").as_text().as_deref(), Some("{a}"));
        assert_eq!(Value::list(&["a", "b"]).as_list().unwrap(), ["a", "b"]);
        assert_eq!(Value::list::<&str>(&[]).as_list().unwrap(), [""; 0]);
        assert_eq!(Value::number(7).as_number(), Some(7));
        assert_eq!(Value::number(7).as_text(), None);
        assert_eq!(Value::text("7").as_number(), None);
    }

    #[test]
    fn names_are_the_same_in_any_case() {
        let mut values = Values::default();
        values.set("{AB},5", Value::number(1));
        values.set("{ab},5", Value::number(2));
        assert_eq!(values.get("{Ab},5"), Some(&Value::number(2)));
        values.remove("{aB},5");
        assert!(values.is_empty());
    }
}
