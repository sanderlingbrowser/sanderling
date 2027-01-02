//! Toasts, which Windows also keeps in its notification center.
//!
//! Windows says in two ways that one was clicked: to the object of the toast while it shows, and to
//! a COM object, which has to be registered, once it lies in the notification center.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};

use windows::Data::Xml::Dom::XmlDocument;
use windows::Foundation::TypedEventHandler;
use windows::UI::Notifications::{
    NotificationSetting, ToastActivatedEventArgs, ToastDismissalReason, ToastNotification,
    ToastNotificationManager, ToastNotifier,
};
use windows::Win32::Foundation::{CLASS_E_NOAGGREGATION, E_POINTER};
use windows::Win32::System::Com::{
    CLSCTX_LOCAL_SERVER, COINIT_MULTITHREADED, CoInitializeEx, CoRegisterClassObject,
    CoRevokeClassObject, IClassFactory, IClassFactory_Impl, REGCLS_MULTIPLEUSE,
};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, REG_SZ, RegSetKeyValueW};
use windows::Win32::UI::Notifications::{
    INotificationActivationCallback, INotificationActivationCallback_Impl,
    NOTIFICATION_USER_INPUT_DATA,
};
use windows::core::{BOOL, GUID, HSTRING, IInspectable, IUnknown, Interface, PCWSTR, Ref, Result};
use windows_core::implement;

use crate::{App, Event, Notice, Tell, files};

/// What Windows calls when one in the notification center was clicked.
const ACTIVATOR: GUID = GUID::from_u128(0x8f1d6c0e_2b57_4b0a_9d53_6a7e41c2f9b8);

/// All of ours have this, so that they can go together.
const GROUP: &str = "sites";

const MOST_BUTTONS: usize = 5;

/// Those that wait for the user. Both ways can tell of the same click.
type Waiting = Arc<Mutex<HashSet<u64>>>;

pub struct System {
    app: App,
    tell: Tell,
    notifier: ToastNotifier,
    /// Kept, as Windows only tells toasts that are still there.
    toasts: HashMap<u64, ToastNotification>,
    waiting: Waiting,
    registration: u32,
}

fn take(waiting: &Waiting, id: u64) -> bool {
    waiting.lock().unwrap_or_else(PoisonError::into_inner).remove(&id)
}

impl System {
    pub fn new(app: &App, tell: &Tell) -> Result<Self> {
        // SAFETY: this thread has nothing else that could need another kind.
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok()?;
        if let Err(error) = files::prepare(&app.folder) {
            log::warn!("No folder for the pictures of notifications: {error}");
        }
        // Windows looks at these when the first one shows.
        let key = format!(r"Software\Classes\AppUserModelId\{}", app.id);
        set(&key, "DisplayName", &app.name)?;
        set(&key, "CustomActivator", &format!("{{{ACTIVATOR:?}}}"))?;
        let waiting = Waiting::default();
        let factory: IClassFactory = Factory {
            tell: tell.clone(),
            waiting: waiting.clone(),
        }
        .into();
        // SAFETY: the factory counts its owners itself.
        let registration = unsafe {
            CoRegisterClassObject(&ACTIVATOR, &factory, CLSCTX_LOCAL_SERVER, REGCLS_MULTIPLEUSE)?
        };
        let id = HSTRING::from(&app.id);
        // What a run that has ended badly has left. Nobody would answer to it.
        let _ = ToastNotificationManager::History().and_then(|all| all.ClearWithId(&id));
        Ok(Self {
            app: app.clone(),
            tell: tell.clone(),
            notifier: ToastNotificationManager::CreateToastNotifierWithId(&id)?,
            toasts: HashMap::new(),
            waiting,
            registration,
        })
    }

    pub fn show(&mut self, notice: Notice) -> Result<()> {
        let id = notice.id;
        // It fails for programs that have not shown any yet.
        let setting = self.notifier.Setting().unwrap_or(NotificationSetting::Enabled);
        if setting != NotificationSetting::Enabled {
            (self.tell)(Event::SwitchedOff(id));
            return Ok(());
        }
        let document = XmlDocument::new()?;
        document.LoadXml(&HSTRING::from(self.text(&notice)))?;
        let toast = ToastNotification::CreateToastNotification(&document)?;
        toast.SetTag(&HSTRING::from(id.to_string()))?;
        toast.SetGroup(&HSTRING::from(GROUP))?;
        toast.SetSuppressPopup(self.toasts.contains_key(&id) && !notice.alerts_again)?;
        // Nobody would answer to it then.
        let _ = toast.SetExpiresOnReboot(true);

        let (tell, waiting) = (self.tell.clone(), self.waiting.clone());
        toast.Activated(&TypedEventHandler::new(
            move |_: Ref<ToastNotification>, arguments: Ref<IInspectable>| {
                let arguments = arguments.ok()?.cast::<ToastActivatedEventArgs>()?.Arguments()?;
                clicked(&arguments.to_string_lossy(), &tell, &waiting);
                Ok(())
            },
        ))?;
        let (tell, waiting) = (self.tell.clone(), self.waiting.clone());
        toast.Dismissed(&TypedEventHandler::new(
            move |_: Ref<ToastNotification>,
                  arguments: Ref<windows::UI::Notifications::ToastDismissedEventArgs>| {
                match arguments.ok()?.Reason()? {
                    ToastDismissalReason::UserCanceled if take(&waiting, id) => {
                        tell(Event::Closed { id, by_user: true });
                    }
                    // It is in the notification center now.
                    ToastDismissalReason::TimedOut => tell(Event::Closed { id, by_user: false }),
                    _ => {}
                }
                Ok(())
            },
        ))?;
        let (tell, waiting) = (self.tell.clone(), self.waiting.clone());
        toast.Failed(&TypedEventHandler::new(move |_, _| {
            if take(&waiting, id) {
                tell(Event::Failed(id));
            }
            Ok(())
        }))?;
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner).insert(id);
        self.notifier.Show(&toast)?;
        self.toasts.insert(id, toast);
        Ok(())
    }

    /// <https://learn.microsoft.com/windows/apps/design/shell/tiles-and-notifications/toast-schema>
    fn text(&self, notice: &Notice) -> String {
        let id = notice.id;
        // Only with buttons does Windows let one stay.
        let scenario = if notice.stays { r#" scenario="reminder""# } else { "" };
        let mut text = format!(
            r#"<toast launch="{}"{scenario}><visual><binding template="ToastGeneric"><text>{}</text><text>{}</text><text placement="attribution">{}</text>"#,
            arguments(id, None),
            escape(&notice.title),
            escape(&notice.body),
            escape(&notice.source),
        );
        for (what, place, picture) in [
            ("icon", r#" placement="appLogoOverride""#, &notice.icon),
            ("image", "", &notice.image),
        ] {
            let file = (picture.as_ref())
                .and_then(|picture| files::write(&self.app.folder, id, what, picture));
            if let Some(file) = file {
                let file = escape(&file.display().to_string());
                text += &format!(r#"<image{place} src="{file}"/>"#);
            }
        }
        text += "</binding></visual>";
        if !notice.buttons.is_empty() || notice.stays {
            text += "<actions>";
            for (index, label) in notice.buttons.iter().take(MOST_BUTTONS - 1).enumerate() {
                text += &format!(
                    r#"<action content="{}" arguments="{}"/>"#,
                    escape(label),
                    arguments(id, Some(index))
                );
            }
            if notice.stays {
                // Windows writes on it what it is for.
                text +=
                    r#"<action activationType="system" arguments="dismiss" content=""/>"#;
            }
            text += "</actions>";
        }
        if notice.is_silent {
            text += r#"<audio silent="true"/>"#;
        }
        text + "</toast>"
    }

    pub fn close(&mut self, id: u64) {
        take(&self.waiting, id);
        if self.toasts.remove(&id).is_some() {
            let _ = ToastNotificationManager::History().and_then(|all| {
                all.RemoveGroupedTagWithId(
                    &HSTRING::from(id.to_string()),
                    &HSTRING::from(GROUP),
                    &HSTRING::from(&self.app.id),
                )
            });
        }
        files::remove(&self.app.folder, id);
    }

    pub fn close_all(&mut self) {
        for id in self.toasts.keys().copied().collect::<Vec<_>>() {
            self.close(id);
        }
    }
}

impl Drop for System {
    fn drop(&mut self) {
        // SAFETY: the number is from when it was registered.
        let _ = unsafe { CoRevokeClassObject(self.registration) };
    }
}

/// What comes back with a click. Two browsers can run at once, and Windows asks any of them.
fn arguments(id: u64, button: Option<usize>) -> String {
    let process = std::process::id();
    match button {
        Some(button) => format!("{process} {id} {button}"),
        None => format!("{process} {id}"),
    }
}

/// The notification and the button. None for those of another browser.
fn read(arguments: &str) -> Option<(u64, Option<usize>)> {
    let mut parts = arguments.split(' ');
    let process: u32 = parts.next()?.parse().ok()?;
    let id = parts.next()?.parse().ok()?;
    let button = parts.next().map(str::parse).transpose().ok()?;
    (process == std::process::id()).then_some((id, button))
}

fn clicked(arguments: &str, tell: &Tell, waiting: &Waiting) {
    if let Some((id, button)) = read(arguments)
        && take(waiting, id)
    {
        tell(Event::Clicked(id, button));
    }
}

fn set(key: &str, name: &str, value: &str) -> Result<()> {
    let value: Vec<u16> = value.encode_utf16().chain([0]).collect();
    // SAFETY: the length is that of the value, in bytes.
    unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(key),
            &HSTRING::from(name),
            REG_SZ.0,
            Some(value.as_ptr().cast()),
            (value.len() * 2) as u32,
        )
    }
    .ok()
}

/// The text is the site's. XML has no place for most control characters, however they are written.
fn escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for letter in text.chars() {
        match letter {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\n' => escaped.push('\n'),
            letter if letter.is_control() || matches!(letter, '\u{fffe}' | '\u{ffff}') => {
                escaped.push(' ')
            }
            letter => escaped.push(letter),
        }
    }
    escaped
}

#[implement(IClassFactory)]
struct Factory {
    tell: Tell,
    waiting: Waiting,
}

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(
        &self,
        outer: Ref<IUnknown>,
        kind: *const GUID,
        object: *mut *mut std::ffi::c_void,
    ) -> Result<()> {
        if object.is_null() || kind.is_null() {
            return Err(E_POINTER.into());
        }
        // SAFETY: it is not null, and the caller's to write to.
        unsafe { *object = std::ptr::null_mut() };
        if outer.is_some() {
            return Err(CLASS_E_NOAGGREGATION.into());
        }
        let activator: INotificationActivationCallback = Activator {
            tell: self.tell.clone(),
            waiting: self.waiting.clone(),
        }
        .into();
        // SAFETY: both are the caller's, and not null.
        unsafe { activator.query(kind, object) }.ok()
    }

    fn LockServer(&self, _: BOOL) -> Result<()> {
        Ok(())
    }
}

#[implement(INotificationActivationCallback)]
struct Activator {
    tell: Tell,
    waiting: Waiting,
}

impl INotificationActivationCallback_Impl for Activator_Impl {
    fn Activate(
        &self,
        _: &PCWSTR,
        arguments: &PCWSTR,
        _: *const NOTIFICATION_USER_INPUT_DATA,
        _: u32,
    ) -> Result<()> {
        if !arguments.is_null() {
            // SAFETY: Windows gives a text that ends with zero.
            let arguments = unsafe { arguments.to_hstring() };
            clicked(&arguments.to_string_lossy(), &self.tell, &self.waiting);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clicks_are_for_the_browser_that_has_shown_it() {
        assert_eq!(read(&arguments(7, None)), Some((7, None)));
        assert_eq!(read(&arguments(7, Some(1))), Some((7, Some(1))));
        assert_eq!(read("0 7"), None);
        assert_eq!(read(""), None);
        assert_eq!(read("x y"), None);
    }

    #[test]
    fn sites_cannot_write_xml() {
        assert_eq!(escape("<a b=\"c\">&\u{1}"), "&lt;a b=&quot;c&quot;&gt;&amp; ");
    }
}
