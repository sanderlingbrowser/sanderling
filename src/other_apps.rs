//! Other apps on this computer, which open the addresses that are not for a browser, such as
//! `mailto:` or `zoommtg:`.
//!
//! Any page can lead to such an address, and what is in it goes to an app that may trust it too
//! much. So ask the user first, and see [`servo::leads_outside`] for what is never handed over. An
//! address never becomes part of a command here, and has no letters that could end one elsewhere.

use percent_encoding::{AsciiSet, CONTROLS, utf8_percent_encode};
use url::Url;

/// What an address may not have in it when it leaves the browser. Windows puts it into a command,
/// between quotes. Everything else that is not a letter, a digit or a sign with a meaning in
/// addresses goes the same way, as in Chrome.
const UNSAFE: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'<')
    .add(b'>')
    .add(b'\\')
    .add(b'^')
    .add(b'`')
    .add(b'{')
    .add(b'|')
    .add(b'}');

/// Commands on Windows end at twice as many.
const LONGEST: usize = 16 * 1024;
/// Of a name.
const MOST_LETTERS: usize = 60;

/// The app that the system has chosen for a kind of address.
#[derive(Clone, Debug, PartialEq)]
pub struct App {
    /// None if the system does not say.
    pub name: Option<String>,
}

/// The app for addresses such as this one. Can take a while, so not on the thread of the windows.
pub fn app_for(url: &Url) -> Option<App> {
    let app = system::app_for(url.scheme())?;
    let name = app.name.map(|name| {
        let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
        name.chars().take(MOST_LETTERS).collect::<String>()
    });
    Some(App {
        name: name.filter(|name| !name.is_empty()),
    })
}

/// Hands an address to its app. Returns false if that did not work. Can take a while too.
pub fn open(url: &Url) -> bool {
    servo::leads_outside(url) && for_system(url).is_some_and(|address| system::open(&address))
}

fn for_system(url: &Url) -> Option<String> {
    let address = utf8_percent_encode(url.as_str(), UNSAFE).to_string();
    (address.len() <= LONGEST).then_some(address)
}

#[cfg(windows)]
mod system {
    use std::ptr::{null, null_mut};

    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Com::{
        COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
    };
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CLASSES_ROOT, HKEY_CURRENT_USER, KEY_QUERY_VALUE, RRF_RT_ANY, RegCloseKey,
        RegGetValueW, RegOpenKeyExW,
    };
    use windows_sys::Win32::UI::Shell::{
        ASSOCF_IS_PROTOCOL, ASSOCSTR, ASSOCSTR_EXECUTABLE, ASSOCSTR_FRIENDLYAPPNAME,
        AssocQueryStringW, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW,
        ShellExecuteExW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    use super::App;

    /// Parts of the system ask for this.
    struct Com(bool);

    impl Com {
        fn new() -> Self {
            let how = COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE;
            // SAFETY: the thread is one of ours. Whether it worked decides about the end.
            Self(unsafe { CoInitializeEx(null(), how as u32) } >= 0)
        }
    }

    impl Drop for Com {
        fn drop(&mut self) {
            if self.0 {
                // SAFETY: goes with the call above, on the same thread.
                unsafe { CoUninitialize() };
            }
        }
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain([0]).collect()
    }

    pub fn app_for(scheme: &str) -> Option<App> {
        let _com = Com::new();
        if !is_for_addresses(scheme) {
            return None;
        }
        let program = ask(scheme, ASSOCSTR_EXECUTABLE);
        let name = ask(scheme, ASSOCSTR_FRIENDLYAPPNAME);
        // Apps from the store have a name, but no program that Windows would tell.
        if program.is_none() && name.is_none() {
            return None;
        }
        let program = program.unwrap_or_default().to_ascii_lowercase();
        // This only asks which app to use, and offers to look for one in the store.
        if program.ends_with("\\openwith.exe") {
            return None;
        }
        Some(App { name })
    }

    /// Kinds of files are in the same place as kinds of addresses, and a program that opens files
    /// does not expect something from a web page.
    fn is_for_addresses(scheme: &str) -> bool {
        let choice = format!(
            r"Software\Microsoft\Windows\Shell\Associations\UrlAssociations\{scheme}\UserChoice"
        );
        !has_key(HKEY_CLASSES_ROOT, scheme)
            || has_value(HKEY_CLASSES_ROOT, scheme, "URL Protocol")
            || has_value(HKEY_CURRENT_USER, &choice, "ProgId")
    }

    fn has_key(root: HKEY, key: &str) -> bool {
        let key = wide(key);
        let mut opened = null_mut();
        // SAFETY: the name ends with a zero, and the key is closed if it was opened.
        unsafe {
            let is_there =
                RegOpenKeyExW(root, key.as_ptr(), 0, KEY_QUERY_VALUE, &mut opened) == ERROR_SUCCESS;
            if is_there {
                RegCloseKey(opened);
            }
            is_there
        }
    }

    fn has_value(root: HKEY, key: &str, name: &str) -> bool {
        let (key, name) = (wide(key), wide(name));
        // SAFETY: both names end with a zero, and nothing is to be written.
        unsafe {
            RegGetValueW(
                root,
                key.as_ptr(),
                name.as_ptr(),
                RRF_RT_ANY,
                null_mut(),
                null_mut(),
                null_mut(),
            ) == ERROR_SUCCESS
        }
    }

    fn ask(scheme: &str, what: ASSOCSTR) -> Option<String> {
        let scheme = wide(scheme);
        let mut text = [0_u16; 1024];
        let mut length = text.len() as u32;
        // SAFETY: the scheme ends with a zero, and `length` is how much room there is.
        let result = unsafe {
            AssocQueryStringW(
                ASSOCF_IS_PROTOCOL,
                what,
                scheme.as_ptr(),
                null(),
                text.as_mut_ptr(),
                &mut length,
            )
        };
        let end = text.iter().position(|unit| *unit == 0)?;
        (result == 0 && end > 0).then(|| String::from_utf16_lossy(&text[..end]))
    }

    pub fn open(address: &str) -> bool {
        let _com = Com::new();
        let address = wide(address);
        let verb = wide("open");
        let mut info = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            // This thread ends right after it.
            fMask: SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
            lpVerb: verb.as_ptr(),
            lpFile: address.as_ptr(),
            nShow: SW_SHOWNORMAL,
            // SAFETY: zero is a valid value for all the rest, and stands for nothing.
            ..unsafe { std::mem::zeroed() }
        };
        // SAFETY: both texts end with a zero and live until this returns.
        unsafe { ShellExecuteExW(&mut info) != 0 }
    }
}

#[cfg(target_os = "macos")]
mod system {
    use objc2::rc::autoreleasepool;
    use objc2_app_kit::NSWorkspace;
    use objc2_foundation::{NSString, NSURL};

    use super::App;

    pub fn app_for(scheme: &str) -> Option<App> {
        autoreleasepool(|_| {
            let address = NSString::from_str(&format!("{scheme}://a"));
            // SAFETY: these only ask, with a valid address.
            let path = unsafe {
                let link = NSURL::URLWithString(&address)?;
                let app = NSWorkspace::sharedWorkspace().URLForApplicationToOpenURL(&link)?;
                app.path()?.to_string()
            };
            let name = std::path::Path::new(&path)
                .file_stem()?
                .to_str()?
                .to_owned();
            Some(App { name: Some(name) })
        })
    }

    pub fn open(address: &str) -> bool {
        autoreleasepool(|_| {
            let address = NSString::from_str(address);
            // SAFETY: the address is a valid one, or there is none.
            unsafe {
                NSURL::URLWithString(&address)
                    .is_some_and(|link| NSWorkspace::sharedWorkspace().openURL(&link))
            }
        })
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod system {
    use std::path::PathBuf;
    use std::process::{Command, Stdio};

    use super::App;

    /// The name of `packaging/linux/sanderling.desktop`. An address that comes back to the browser
    /// would go round in circles.
    const OWN: &str = "sanderling.desktop";

    pub fn app_for(scheme: &str) -> Option<App> {
        // It cannot see the other apps there. The system asks which one, or says that there is none.
        if crate::flatpak::id().is_some() {
            return Some(App { name: None });
        }
        let output = Command::new("xdg-mime")
            .args(["query", "default", &format!("x-scheme-handler/{scheme}")])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        let entry = String::from_utf8(output.stdout).ok()?;
        let entry = entry.split([';', '\n']).next()?.trim();
        if !entry.ends_with(".desktop")
            || entry.contains('/')
            || entry.contains("..")
            || entry == OWN
        {
            return None;
        }
        // The system can remember an app that is gone.
        let text = folders().find_map(|folder| read(&folder, entry))?;
        Some(App { name: name(&text) })
    }

    /// Where the entries of apps are.
    fn folders() -> impl Iterator<Item = PathBuf> {
        let home = std::env::var_os("XDG_DATA_HOME")
            .filter(|folder| !folder.is_empty())
            .map(PathBuf::from)
            .or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".local/share")));
        let shared = std::env::var_os("XDG_DATA_DIRS")
            .filter(|folders| !folders.is_empty())
            .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
        let shared: Vec<_> = std::env::split_paths(&shared).collect();
        home.into_iter()
            .chain(shared)
            .map(|folder| folder.join("applications"))
    }

    /// `kde-mail.desktop` can also be `kde/mail.desktop`.
    fn read(folder: &std::path::Path, entry: &str) -> Option<String> {
        let mut entry = entry.to_owned();
        loop {
            if let Ok(text) = std::fs::read_to_string(folder.join(&entry)) {
                return Some(text);
            }
            let dash = entry.find('-')?;
            entry.replace_range(dash..=dash, "/");
        }
    }

    pub(super) fn name(entry: &str) -> Option<String> {
        let mut lines = entry.lines().map(str::trim);
        lines.find(|line| *line == "[Desktop Entry]")?;
        lines
            .take_while(|line| !line.starts_with('['))
            .find_map(|line| Some(line.strip_prefix("Name")?.trim_start().strip_prefix('=')?))
            .map(|name| name.trim().to_owned())
    }

    pub fn open(address: &str) -> bool {
        let mut command = Command::new("xdg-open");
        for (name, _) in std::env::vars_os() {
            if name.to_string_lossy().starts_with("SANDERLING_") {
                command.env_remove(name);
            }
        }
        let process = command.arg(address).stdin(Stdio::null()).spawn();
        let Ok(mut process) = process else {
            return false;
        };
        // On some desktops it stays for as long as the app is open.
        for _ in 0..30 {
            match process.try_wait() {
                Ok(Some(status)) => return status.success(),
                Ok(None) => std::thread::sleep(std::time::Duration::from_millis(100)),
                Err(_) => return false,
            }
        }
        // Otherwise it stays around as a zombie.
        std::thread::spawn(move || process.wait());
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_ends_a_command() {
        let address = |url: &str| for_system(&Url::parse(url).unwrap()).unwrap();
        assert_eq!(
            address(r#"some-app:a" --run "calc.exe" `b` $(c) ^&|<>\{}é"#),
            "some-app:a%22%20--run%20%22calc.exe%22%20%60b%60%20$(c)%20%5E&%7C%3C%3E%5C%7B%7D%C3%A9"
        );
        // What is in a code already stays as it is.
        let whole = "some-app://sign/in?code=a.b-c_d~e&scope=a+b&iss=https%3A%2F%2Fexample.com#x";
        assert_eq!(address(whole), whole);
        let long = Url::parse(&format!("some-app:{}", "a".repeat(LONGEST))).unwrap();
        assert_eq!(for_system(&long), None);
        assert!(!open(&long));
        assert!(!open(&Url::parse("file:///etc/hosts").unwrap()));
    }

    #[cfg(not(any(windows, target_os = "macos")))]
    #[test]
    fn names_of_entries() {
        let name = system::name;
        assert_eq!(
            name(
                "# A\n[Desktop Entry]\nName[de]=Post\nName = Mail\n[Desktop Action new]\nName=New\n"
            ),
            Some("Mail".into())
        );
        assert_eq!(name("[Desktop Entry]\nExec=a\n[Other]\nName=New"), None);
    }
}
