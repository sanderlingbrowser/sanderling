//! Lets processes in app containers read the drivers that are installed for Vulkan.
//!
//! Windows puts the drivers of graphics cards where every app may read them. Others only register
//! their files, which can be in any folder. The locked-in process with WebGL would not find a
//! driver then, although the browser itself would.

use std::ffi::{OsStr, OsString};
use std::io;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::ptr;

use windows_sys::Win32::Foundation::{CloseHandle, ERROR_MORE_DATA, ERROR_SUCCESS, LocalFree};
use windows_sys::Win32::Security::Authorization::{
    EXPLICIT_ACCESS_W, GRANT_ACCESS, GetNamedSecurityInfoW, SE_FILE_OBJECT, SetEntriesInAclW,
    SetNamedSecurityInfoW, TRUSTEE_IS_SID, TRUSTEE_W,
};
use windows_sys::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACL, CreateWellKnownSid, DACL_SECURITY_INFORMATION, EqualSid, GetAce,
    GetTokenInformation, INHERIT_ONLY_ACE, SECURITY_MAX_SID_SIZE, TOKEN_ELEVATION, TOKEN_QUERY,
    TokenElevation, WinBuiltinAnyPackageSid,
};
use windows_sys::Win32::Storage::FileSystem::{FILE_GENERIC_EXECUTE, FILE_GENERIC_READ};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, REG_DWORD, RegCloseKey, RegEnumValueW,
    RegOpenKeyExW,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

use crate::launch::{check, wide};

/// `ACCESS_ALLOWED_ACE_TYPE`
const ALLOWED: u8 = 0;

/// Every app may read these files from now on, as with drivers that Windows has installed. It is
/// only done for files that need it, and never for folders. Returns the files that this user may
/// not change.
pub fn open_vulkan_drivers() -> Vec<(PathBuf, io::Error)> {
    let mut files = Vec::new();
    // Programs can bring their own.
    if let Some(folder) = std::env::current_exe().ok().as_deref().and_then(Path::parent) {
        files.push(folder.join("vulkan-1.dll"));
    }
    // Every program of the user can write to the second one. If this process may do more than they
    // can, they must not choose the files. The loader of Vulkan leaves it out then, too.
    let mut roots = vec![HKEY_LOCAL_MACHINE];
    if !is_elevated() {
        roots.push(HKEY_CURRENT_USER);
    }
    for root in roots {
        for description in registered(root) {
            // Anything can be in the registry. Only such files are of use to the process.
            if !has_extension(&description, "json") {
                continue;
            }
            let library = std::fs::read_to_string(&description)
                .ok()
                .and_then(|text| library_path(&text))
                .and_then(|library| Some(description.parent()?.join(library)))
                .filter(|library| has_extension(library, "dll"));
            files.push(description);
            files.extend(library);
        }
    }
    files.retain(|file| file.is_absolute() && file.is_file());
    let opened = files.into_iter().map(|file| {
        let result = let_apps_read(&file);
        (file, result)
    });
    opened
        .filter_map(|(file, result)| Some((file, result.err()?)))
        .collect()
}

/// Whether this process runs with the rights of an administrator, also if that is not known.
fn is_elevated() -> bool {
    let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 1 };
    let mut token = ptr::null_mut();
    // SAFETY: the size is that of the structure, and the handle is closed once.
    unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) != 0 {
            let size = size_of::<TOKEN_ELEVATION>() as u32;
            let (into, mut written) = ((&raw mut elevation).cast(), 0);
            if GetTokenInformation(token, TokenElevation, into, size, &mut written) == 0 {
                elevation.TokenIsElevated = 1;
            }
            CloseHandle(token);
        }
    }
    elevation.TokenIsElevated != 0
}

fn has_extension(path: &Path, wanted: &str) -> bool {
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case(wanted))
}

/// The names of the values are the paths of the descriptions. A driver whose value is not 0 is
/// switched off.
fn registered(root: HKEY) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let place = wide(OsStr::new("SOFTWARE\\Khronos\\Vulkan\\Drivers"));
    let mut key = ptr::null_mut();
    // SAFETY: the sizes are those of the buffers, and the key is open until the end.
    unsafe {
        if RegOpenKeyExW(root, place.as_ptr(), 0, KEY_READ, &mut key) != ERROR_SUCCESS {
            return found;
        }
        // The longest name that a value can have.
        let mut name = vec![0_u16; 16384];
        for index in 0.. {
            let mut length = name.len() as u32;
            let (mut kind, mut value, mut size) = (0, 1_u32, 4);
            let result = RegEnumValueW(
                key,
                index,
                name.as_mut_ptr(),
                &mut length,
                ptr::null(),
                &mut kind,
                (&raw mut value).cast(),
                &mut size,
            );
            match result {
                ERROR_SUCCESS if kind == REG_DWORD && value == 0 => {
                    found.push(OsString::from_wide(&name[..length as usize]).into());
                }
                // Something else that does not fit.
                ERROR_SUCCESS | ERROR_MORE_DATA => {}
                _ => break,
            }
        }
        RegCloseKey(key);
    }
    found
}

/// The value of "library_path" in the description of a driver, which is JSON.
fn library_path(text: &str) -> Option<String> {
    let (_, rest) = text.split_once("\"library_path\"")?;
    let rest = rest.trim_start().strip_prefix(':')?.trim_start();
    let mut characters = rest.strip_prefix('"')?.chars();
    let mut path = String::new();
    loop {
        match characters.next()? {
            '"' => return Some(path),
            '\\' => match characters.next()? {
                character @ ('\\' | '/' | '"') => path.push(character),
                'u' => {
                    let digits: String = characters.by_ref().take(4).collect();
                    path.push(char::from_u32(u32::from_str_radix(&digits, 16).ok()?)?);
                }
                _ => return None,
            },
            character => path.push(character),
        }
    }
}

fn let_apps_read(file: &Path) -> io::Result<()> {
    const NEEDED: u32 = FILE_GENERIC_READ | FILE_GENERIC_EXECUTE;
    let name = wide(file.as_os_str());
    let mut sid = [0_u32; SECURITY_MAX_SID_SIZE as usize / 4];
    let sid_pointer = sid.as_mut_ptr().cast();
    // SAFETY: the buffer is large enough for every SID. What the calls return is checked, used
    // before it is freed, and freed once.
    unsafe {
        let mut size = SECURITY_MAX_SID_SIZE;
        check(CreateWellKnownSid(
            WinBuiltinAnyPackageSid,
            ptr::null_mut(),
            sid_pointer,
            &mut size,
        ))?;
        let mut list: *mut ACL = ptr::null_mut();
        let mut descriptor = ptr::null_mut();
        succeeded(GetNamedSecurityInfoW(
            name.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut list,
            ptr::null_mut(),
            &mut descriptor,
        ))?;
        // Without a list, everybody may do everything.
        let result = if list.is_null() || allows(list, sid_pointer, NEEDED) {
            Ok(())
        } else {
            let entry = EXPLICIT_ACCESS_W {
                grfAccessPermissions: NEEDED,
                grfAccessMode: GRANT_ACCESS,
                grfInheritance: 0,
                Trustee: TRUSTEE_W {
                    TrusteeForm: TRUSTEE_IS_SID,
                    ptstrName: sid_pointer.cast(),
                    ..Default::default()
                },
            };
            let mut new = ptr::null_mut();
            succeeded(SetEntriesInAclW(1, &entry, list, &mut new)).and_then(|()| {
                let result = succeeded(SetNamedSecurityInfoW(
                    name.as_ptr(),
                    SE_FILE_OBJECT,
                    DACL_SECURITY_INFORMATION,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    new,
                    ptr::null(),
                ));
                LocalFree(new.cast());
                result
            })
        };
        LocalFree(descriptor);
        result
    }
}

/// # Safety
///
/// Both must point to what their types say.
unsafe fn allows(
    list: *const ACL,
    sid: windows_sys::Win32::Security::PSID,
    needed: u32,
) -> bool {
    // SAFETY: the list has as many entries as it says, and those that allow something start with
    // these fields.
    unsafe {
        let mut allowed = 0;
        for index in 0..u32::from((*list).AceCount) {
            let mut entry = ptr::null_mut();
            if check(GetAce(list, index, &mut entry)).is_err() {
                return false;
            }
            let entry = entry.cast::<ACCESS_ALLOWED_ACE>();
            let header = (*entry).Header;
            if header.AceType == ALLOWED
                && u32::from(header.AceFlags) & INHERIT_ONLY_ACE == 0
                && EqualSid((&raw const (*entry).SidStart).cast_mut().cast(), sid) != 0
            {
                allowed |= (*entry).Mask;
            }
        }
        allowed & needed == needed
    }
}

fn succeeded(code: u32) -> io::Result<()> {
    if code == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(code as i32))
    }
}

#[cfg(test)]
mod tests {
    use super::library_path;

    #[test]
    fn descriptions_name_their_library() {
        let text = r#"{ "ICD": { "api_version": "1.4", "library_path" : ".\\a\\b\u00e4.dll" } }"#;
        assert_eq!(library_path(text).as_deref(), Some(".\\a\\b\u{e4}.dll"));
        assert_eq!(library_path(r#"{ "ICD": { "library_path": 3 } }"#), None);
        assert_eq!(library_path(r#"{ "library_path": "never ends"#), None);
    }
}
