//! What installing needs from Windows: dialogs, shortcuts, and the list of installed apps.

use std::cell::Cell;
use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError, channel};

use semver::Version;
use windows::Win32::Foundation::{HWND, LPARAM, PROPERTYKEY, S_OK, WPARAM};
use windows::Win32::Storage::EnhancedStorage::{
    PKEY_AppUserModel_ID, PKEY_AppUserModel_RelaunchCommand,
    PKEY_AppUserModel_RelaunchDisplayNameResource, PKEY_AppUserModel_RelaunchIconResource,
};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoTaskMemFree, IPersistFile, STGM_READWRITE,
};
use windows::Win32::System::LibraryLoader::{
    LOAD_LIBRARY_SEARCH_SYSTEM32, SetDefaultDllDirectories,
};
use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_DWORD, REG_SZ, RegDeleteTreeW, RegSetKeyValueW,
};
use windows::Win32::UI::Controls::{
    TASKDIALOG_BUTTON, TASKDIALOG_FLAGS, TASKDIALOG_NOTIFICATIONS, TASKDIALOGCONFIG,
    TASKDIALOGCONFIG_0, TD_ERROR_ICON, TDCBF_CANCEL_BUTTON, TDCBF_CLOSE_BUTTON,
    TDF_ALLOW_DIALOG_CANCELLATION, TDF_CALLBACK_TIMER, TDF_SHOW_MARQUEE_PROGRESS_BAR,
    TDF_SIZE_TO_CONTENT, TDF_VERIFICATION_FLAG_CHECKED, TDM_CLICK_BUTTON, TDM_ENABLE_BUTTON,
    TDM_SET_PROGRESS_BAR_MARQUEE, TDN_CREATED, TDN_TIMER, TaskDialogIndirect,
};
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow};
use windows::Win32::UI::Shell::{
    FOLDERID_Desktop, FOLDERID_Programs, FOLDERID_UserPinned, IShellLinkW, KF_FLAG_DEFAULT,
    SHGetKnownFolderPath, SetCurrentProcessExplicitAppUserModelID, ShellLink,
};
use windows::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, IDCANCEL, SendMessageW};
use windows::core::{BOOL, GUID, HRESULT, HSTRING, Interface, PCWSTR, Result, w};

use crate::install::{Installation, without_reopening};
use crate::{NAME, UNINSTALLER, default_browser};

/// What Windows knows the browser by. Windows and shortcuts that have it share one button on
/// the taskbar, whichever version of the program they belong to.
pub const APP_ID: &str = "Sanderling.Browser";

const UNINSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Sanderling";

/// The number that the button which is not Cancel has.
const YES: i32 = 100;

/// Has Windows look for DLLs in its own folder only, and not next to the program, where others may
/// have put some. Comes first in every program here. What is loaded even before that is covered
/// by build.rs.
pub fn load_from_system_only() {
    // SAFETY: only changes where Windows looks from now on.
    // It cannot fail on Windows 10 and later, and there is nothing better to do then.
    let _ = unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32) };
}

// Dialogs

pub struct Question<'a> {
    pub heading: &'a str,
    pub text: &'a str,
    /// What the button says that is not Cancel.
    pub button: &'a str,
    pub check_box: Option<&'a str>,
    pub is_checked: bool,
}

/// Returns None for Cancel, and otherwise whether the box is checked.
pub fn ask(question: &Question) -> Option<bool> {
    let (heading, text) = (
        HSTRING::from(question.heading),
        HSTRING::from(question.text),
    );
    let button = HSTRING::from(question.button);
    let check_box = question.check_box.map(HSTRING::from);
    let buttons = [TASKDIALOG_BUTTON {
        nButtonID: YES,
        pszButtonText: PCWSTR(button.as_ptr()),
    }];
    let mut flags = TDF_ALLOW_DIALOG_CANCELLATION;
    if question.is_checked {
        flags |= TDF_VERIFICATION_FLAG_CHECKED;
    }
    let mut config = config(&heading, &text, flags);
    config.dwCommonButtons = TDCBF_CANCEL_BUTTON;
    config.cButtons = 1;
    config.pButtons = buttons.as_ptr();
    if let Some(check_box) = &check_box {
        config.pszVerificationText = PCWSTR(check_box.as_ptr());
    }
    let (mut pressed, mut is_checked) = (0, BOOL(0));
    // SAFETY: all that `config` points to lives until the end of this function.
    let shown =
        unsafe { TaskDialogIndirect(&config, Some(&mut pressed), None, Some(&mut is_checked)) };
    (shown.is_ok() && pressed == YES).then(|| is_checked.as_bool())
}

pub fn show_error(text: &str) {
    let (heading, text) = (HSTRING::from("That did not work"), HSTRING::from(text));
    let mut config = config(&heading, &text, TDF_ALLOW_DIALOG_CANCELLATION);
    config.dwCommonButtons = TDCBF_CLOSE_BUTTON;
    config.Anonymous1.pszMainIcon = TD_ERROR_ICON;
    // SAFETY: as in `ask`.
    let _ = unsafe { TaskDialogIndirect(&config, None, None, None) };
}

/// Shows that something is going on until the work is done, on another thread.
pub fn wait_for(
    heading: &str,
    work: impl FnOnce() -> std::result::Result<(), String> + Send + 'static,
) -> std::result::Result<(), String> {
    struct Waiting {
        receiver: Receiver<std::result::Result<(), String>>,
        result: Cell<Option<std::result::Result<(), String>>>,
    }

    /// Asks a few times a second whether the work is done, and closes the dialog then.
    unsafe extern "system" fn notice(
        window: HWND,
        message: TASKDIALOG_NOTIFICATIONS,
        _: WPARAM,
        _: LPARAM,
        waiting: isize,
    ) -> HRESULT {
        // SAFETY: `wait_for` passes its own, which lives longer than the dialog.
        let waiting = unsafe { &*(waiting as *const Waiting) };
        let send = |message: i32, value: usize, more: isize| {
            let (value, more) = (Some(WPARAM(value)), Some(LPARAM(more)));
            // SAFETY: the window is the dialog that calls this.
            unsafe { SendMessageW(window, message as u32, value, more) };
        };
        let button = IDCANCEL.0 as usize;
        if message == TDN_CREATED {
            send(TDM_SET_PROGRESS_BAR_MARQUEE.0, 1, 0);
            // There is always a button, but nothing to stop half way.
            send(TDM_ENABLE_BUTTON.0, button, 0);
        } else if message == TDN_TIMER {
            match waiting.receiver.try_recv() {
                Err(TryRecvError::Empty) => return S_OK,
                result => waiting.result.set(result.ok()),
            }
            send(TDM_ENABLE_BUTTON.0, button, 1);
            send(TDM_CLICK_BUTTON.0, button, 0);
        }
        S_OK
    }

    let (sender, receiver) = channel();
    std::thread::spawn(move || sender.send(work()));
    let waiting = Waiting {
        receiver,
        result: Cell::new(None),
    };
    let (heading, text) = (
        HSTRING::from(heading),
        HSTRING::from("This takes a moment."),
    );
    let flags = TDF_SHOW_MARQUEE_PROGRESS_BAR | TDF_CALLBACK_TIMER;
    let mut config = config(&heading, &text, flags);
    config.dwCommonButtons = TDCBF_CANCEL_BUTTON;
    config.pfCallback = Some(notice);
    config.lpCallbackData = &raw const waiting as isize;
    // SAFETY: as in `ask`.
    let _ = unsafe { TaskDialogIndirect(&config, None, None, None) };
    // Without the dialog, or when it was closed too early, the work goes on all the same.
    let result = waiting
        .result
        .take()
        .or_else(|| waiting.receiver.recv().ok());
    result.unwrap_or_else(|| Err("Something went wrong.".into()))
}

fn config(heading: &HSTRING, text: &HSTRING, flags: TASKDIALOG_FLAGS) -> TASKDIALOGCONFIG {
    TASKDIALOGCONFIG {
        cbSize: size_of::<TASKDIALOGCONFIG>() as u32,
        dwFlags: flags | TDF_SIZE_TO_CONTENT,
        pszWindowTitle: w!("Sanderling"),
        pszMainInstruction: PCWSTR(heading.as_ptr()),
        pszContent: PCWSTR(text.as_ptr()),
        Anonymous1: TASKDIALOGCONFIG_0 {
            pszMainIcon: PCWSTR::null(),
        },
        ..Default::default()
    }
}

/// Lets a program that was just started put its window in front, as this one could.
pub fn let_come_to_front(process: u32) {
    // SAFETY: takes a number. It fails if this program may not do so itself, which is fine.
    let _ = unsafe { AllowSetForegroundWindow(process) };
}

/// Tells Windows which shortcuts this process belongs to.
pub fn set_app_id() {
    // SAFETY: takes a text.
    let _ = unsafe { SetCurrentProcessExplicitAppUserModelID(&HSTRING::from(APP_ID)) };
}

/// Tells the taskbar how to start the browser again. Without it, some would pin the program of this
/// very version, which is gone two updates later.
pub fn set_restart(window: isize, installation: &Installation) -> Result<()> {
    let launcher = installation.launcher();
    let window = HWND(window as *mut _);
    // SAFETY: a window of this process, and all texts are copied.
    unsafe {
        let properties: IPropertyStore = SHGetPropertyStoreForWindow(window)?;
        let set =
            |key: &PROPERTYKEY, text: &str| properties.SetValue(key, &PROPVARIANT::from(text));
        let command = format!("\"{}\"", launcher.display());
        set(&PKEY_AppUserModel_RelaunchCommand, &command)?;
        set(&PKEY_AppUserModel_RelaunchDisplayNameResource, NAME)?;
        let icon = format!("{},0", launcher.display());
        set(&PKEY_AppUserModel_RelaunchIconResource, &icon)?;
        // The taskbar goes by the others once the window has this.
        set(&PKEY_AppUserModel_ID, APP_ID)
    }
}

/// Has to come before the window closes, or Windows keeps those texts.
pub fn forget_restart(window: isize) -> Result<()> {
    // SAFETY: a window of this process.
    let properties: IPropertyStore =
        unsafe { SHGetPropertyStoreForWindow(HWND(window as *mut _))? };
    for key in [
        PKEY_AppUserModel_RelaunchCommand,
        PKEY_AppUserModel_RelaunchDisplayNameResource,
        PKEY_AppUserModel_RelaunchIconResource,
        PKEY_AppUserModel_ID,
    ] {
        // SAFETY: both live until the call is over.
        unsafe { properties.SetValue(&key, &PROPVARIANT::default())? };
    }
    Ok(())
}

// Shortcuts

/// Leads what the user has pinned to the taskbar, and what was made from that, to the launcher, if it
/// leads to the program of one version, and takes out what was only for one restart. Returns how many
/// there were.
pub fn repair_pins(installation: &Installation) -> Result<usize> {
    let pins = known_folder(&FOLDERID_UserPinned)?.join("TaskBar");
    Ok(repair_shortcuts(installation, &pins))
}

/// The same for the shortcuts in a folder.
pub fn repair_shortcuts(installation: &Installation, folder: &Path) -> usize {
    // SAFETY: as in `add_shortcuts`.
    let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let entries = std::fs::read_dir(folder).into_iter().flatten().flatten();
    entries
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .is_some_and(|end| end.eq_ignore_ascii_case("lnk"))
        })
        .filter(|path| repair_shortcut(installation, path).unwrap_or(false))
        .count()
}

/// Keeps what else the user has changed in it, such as its name and keys.
fn repair_shortcut(installation: &Installation, path: &Path) -> Result<bool> {
    // SAFETY: the texts live until the calls are over, and the buffer knows its length.
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        let file = link.cast::<IPersistFile>()?;
        file.Load(&HSTRING::from(path), STGM_READWRITE)?;
        let mut target = [0; 1024];
        link.GetPath(&mut target, std::ptr::null_mut(), 0)?;
        let length = target.iter().position(|letter| *letter == 0).unwrap_or(0);
        let target = PathBuf::from(OsString::from_wide(&target[..length]));
        let mut arguments = [0; 2048];
        link.GetArguments(&mut arguments)?;
        let length = arguments.iter().position(|letter| *letter == 0);
        let arguments = String::from_utf16_lossy(&arguments[..length.unwrap_or(0)]);
        let is_of_one_version = installation.is_of_one_version(&target);
        let arguments = without_reopening(&arguments)
            .filter(|_| is_of_one_version || installation.is_launcher(&target));
        if let Some(arguments) = &arguments {
            link.SetArguments(&HSTRING::from(arguments))?;
        } else if !is_of_one_version {
            return Ok(false);
        }
        let program = HSTRING::from(installation.launcher().as_path());
        link.SetPath(&program)?;
        link.SetWorkingDirectory(&HSTRING::from(installation.root()))?;
        link.SetIconLocation(&program, 0)?;
        let properties: IPropertyStore = link.cast()?;
        properties.SetValue(&PKEY_AppUserModel_ID, &PROPVARIANT::from(APP_ID))?;
        properties.Commit()?;
        file.Save(&HSTRING::from(path), true)?;
    }
    Ok(true)
}

pub fn add_shortcuts(installation: &Installation, on_desktop: bool) -> Result<()> {
    // SAFETY: balanced by the end of the process. It may have been done before.
    let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    add_shortcut(installation, &shortcut(&FOLDERID_Programs)?)?;
    if on_desktop {
        add_shortcut(installation, &shortcut(&FOLDERID_Desktop)?)?;
    }
    Ok(())
}

fn shortcut(folder: &GUID) -> Result<PathBuf> {
    Ok(known_folder(folder)?.join(format!("{NAME}.lnk")))
}

fn known_folder(folder: &GUID) -> Result<PathBuf> {
    // SAFETY: the text is copied before its memory is given back.
    unsafe {
        let text = SHGetKnownFolderPath(folder, KF_FLAG_DEFAULT, None)?;
        let folder = text.to_hstring().to_os_string();
        CoTaskMemFree(Some(text.0.cast()));
        Ok(PathBuf::from(folder))
    }
}

fn add_shortcut(installation: &Installation, path: &Path) -> Result<()> {
    let program = HSTRING::from(installation.launcher().as_path());
    let folder = HSTRING::from(installation.root());
    const ID: PROPERTYKEY = PKEY_AppUserModel_ID;
    // SAFETY: all texts live until the calls are over.
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(&program)?;
        link.SetWorkingDirectory(&folder)?;
        link.SetIconLocation(&program, 0)?;
        let properties: IPropertyStore = link.cast()?;
        properties.SetValue(&ID, &PROPVARIANT::from(APP_ID))?;
        properties.Commit()?;
        link.cast::<IPersistFile>()?
            .Save(&HSTRING::from(path), true)
    }
}

// The list of installed apps

/// Adds the browser to the list of installed apps, or updates its version there, and to the list from
/// which the user chooses the default browser.
pub fn register(installation: &Installation, version: &Version) -> Result<()> {
    let uninstaller = installation.root().join(UNINSTALLER);
    let uninstall = format!("\"{}\"", uninstaller.display());
    let texts = [
        ("DisplayName", NAME.to_owned()),
        ("DisplayVersion", version.to_string()),
        ("DisplayIcon", installation.launcher().display().to_string()),
        ("Publisher", NAME.to_owned()),
        ("URLInfoAbout", "https://sanderlingbrowser.com".to_owned()),
        ("InstallLocation", installation.root().display().to_string()),
        ("QuietUninstallString", format!("{uninstall} /S")),
        ("UninstallString", uninstall),
    ];
    for (name, text) in texts {
        let text: Vec<u8> = Path::new(&text)
            .as_os_str()
            .encode_wide()
            .chain([0])
            .flat_map(u16::to_le_bytes)
            .collect();
        set_value(name, REG_SZ.0, &text)?;
    }
    let kilobytes = size(&installation.folder(version)) / 1024;
    set_value(
        "EstimatedSize",
        REG_DWORD.0,
        &(kilobytes as u32).to_le_bytes(),
    )?;
    set_value("NoModify", REG_DWORD.0, &1u32.to_le_bytes())?;
    set_value("NoRepair", REG_DWORD.0, &1u32.to_le_bytes())?;
    default_browser::register(&installation.launcher())
}

fn set_value(name: &str, kind: u32, value: &[u8]) -> Result<()> {
    // SAFETY: the length is that of the value.
    unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(UNINSTALL_KEY),
            &HSTRING::from(name),
            kind,
            Some(value.as_ptr().cast()),
            value.len() as u32,
        )
    }
    .ok()
}

/// Removes the shortcuts and the entry in the list of apps, also in that of browsers.
pub fn unregister() {
    default_browser::unregister();
    for folder in [&FOLDERID_Programs, &FOLDERID_Desktop] {
        if let Ok(path) = shortcut(folder) {
            let _ = std::fs::remove_file(path);
        }
    }
    // SAFETY: takes texts only.
    let _ = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(UNINSTALL_KEY)) };
    // The browser makes this one with its first notification.
    let notifications = HSTRING::from(format!(r"Software\Classes\AppUserModelId\{APP_ID}"));
    // SAFETY: the same.
    let _ = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, &notifications) };
}

fn size(folder: &Path) -> u64 {
    let entries = std::fs::read_dir(folder).into_iter().flatten().flatten();
    entries
        .map(|entry| match entry.metadata() {
            Ok(data) if data.is_dir() => size(&entry.path()),
            Ok(data) => data.len(),
            Err(_) => 0,
        })
        .sum()
}
