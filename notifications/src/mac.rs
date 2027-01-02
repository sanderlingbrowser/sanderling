//! Through macOS' notification center. That only takes them from an app, so a program that was
//! started without its bundle has none.

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use block2::{DynBlock, RcBlock};
use objc2::rc::Retained;
use objc2::runtime::{Bool, NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{AnyThread, DefinedClass, define_class, msg_send};
use objc2_foundation::{NSArray, NSBundle, NSError, NSSet, NSString, NSURL};
use objc2_user_notifications::{
    UNAuthorizationOptions, UNMutableNotificationContent, UNNotification, UNNotificationAction,
    UNNotificationActionOptions, UNNotificationAttachment, UNNotificationCategory,
    UNNotificationCategoryOptions, UNNotificationDefaultActionIdentifier,
    UNNotificationDismissActionIdentifier, UNNotificationPresentationOptions,
    UNNotificationRequest, UNNotificationResponse, UNNotificationSound, UNUserNotificationCenter,
    UNUserNotificationCenterDelegate,
};

use crate::{App, Event, Notice, Tell, files};

/// How long the user can think about the system's question. What comes meanwhile waits.
const MOST_QUESTION: Duration = Duration::from_secs(120);
const MOST_ANSWER: Duration = Duration::from_secs(5);

type Waiting = Arc<Mutex<HashSet<u64>>>;

pub struct System {
    app: App,
    tell: Tell,
    center: Retained<UNUserNotificationCenter>,
    /// The center only has a weak pointer to it.
    _delegate: Retained<Delegate>,
    waiting: Waiting,
    /// The kinds of notifications, which macOS wants to know: one for each set of buttons.
    categories: HashMap<Vec<String>, Retained<UNNotificationCategory>>,
}

pub struct Ivars {
    tell: Tell,
    waiting: Waiting,
}

fn take(waiting: &Waiting, id: u64) -> bool {
    waiting.lock().unwrap_or_else(PoisonError::into_inner).remove(&id)
}

define_class!(
    // SAFETY: NSObject has no rules for classes made from it.
    #[unsafe(super(NSObject))]
    #[name = "SanderlingNotificationDelegate"]
    #[ivars = Ivars]
    pub struct Delegate;

    // SAFETY: nothing is left out.
    unsafe impl NSObjectProtocol for Delegate {}

    // SAFETY: the types are those of the protocol.
    unsafe impl UNUserNotificationCenterDelegate for Delegate {
        #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
        fn will_present(
            &self,
            _: &UNUserNotificationCenter,
            _: &UNNotification,
            done: &DynBlock<dyn Fn(UNNotificationPresentationOptions)>,
        ) {
            // Also while the browser is in front.
            done.call((UNNotificationPresentationOptions::Banner
                | UNNotificationPresentationOptions::List
                | UNNotificationPresentationOptions::Sound,));
        }

        #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
        fn did_receive(
            &self,
            _: &UNUserNotificationCenter,
            response: &UNNotificationResponse,
            done: &DynBlock<dyn Fn()>,
        ) {
            let request = response.notification().request();
            let action = response.actionIdentifier();
            if let Some(id) = own_id(&request.identifier().to_string())
                && take(&self.ivars().waiting, id)
            {
                // SAFETY: both are always there.
                let (opens, closes) = unsafe {
                    (UNNotificationDefaultActionIdentifier, UNNotificationDismissActionIdentifier)
                };
                let event = if *action == *closes {
                    Some(Event::Closed { id, by_user: true })
                } else if *action == *opens {
                    Some(Event::Clicked(id, None))
                } else {
                    let button = action.to_string().parse().ok();
                    button.map(|button| Event::Clicked(id, Some(button)))
                };
                if let Some(event) = event {
                    (self.ivars().tell)(event);
                }
            }
            done.call(());
        }
    }
);

impl Delegate {
    fn new(tell: Tell, waiting: Waiting) -> Retained<Self> {
        let this = Self::alloc().set_ivars(Ivars { tell, waiting });
        // SAFETY: that is how NSObject begins.
        unsafe { msg_send![super(this), init] }
    }
}

/// One from before a crash can still be there, with a number that is another one's now.
fn identifier(id: u64) -> String {
    format!("{}-{id}", std::process::id())
}

fn own_id(identifier: &str) -> Option<u64> {
    let (process, id) = identifier.split_once('-')?;
    let is_own = process.parse() == Ok(std::process::id());
    is_own.then(|| id.parse().ok())?
}

impl System {
    pub fn new(app: &App, tell: &Tell) -> Result<Self, String> {
        // Without one, asking for the center ends the program.
        if NSBundle::mainBundle().bundleIdentifier().is_none() {
            return Err("this is not an app".into());
        }
        if let Err(error) = files::prepare(&app.folder) {
            log::warn!("No folder for the pictures of notifications: {error}");
        }
        let center = UNUserNotificationCenter::currentNotificationCenter();
        let waiting = Waiting::default();
        let delegate = Delegate::new(tell.clone(), waiting.clone());
        center.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        center.removeAllDeliveredNotifications();
        Ok(Self {
            app: app.clone(),
            tell: tell.clone(),
            center,
            _delegate: delegate,
            waiting,
            categories: HashMap::new(),
        })
    }

    /// macOS asks the user the first time, and answers by itself from then on.
    fn is_allowed(&self) -> bool {
        let (sender, answer) = channel();
        let block = RcBlock::new(move |is_allowed: Bool, _: *mut NSError| {
            let _ = sender.send(is_allowed.as_bool());
        });
        let mut options = UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound;
        if cfg!(feature = "quiet") {
            options |= UNAuthorizationOptions::Provisional;
        }
        self.center.requestAuthorizationWithOptions_completionHandler(options, &block);
        answer.recv_timeout(MOST_QUESTION).unwrap_or(false)
    }

    pub fn show(&mut self, notice: Notice) -> Result<(), String> {
        let id = notice.id;
        if !self.is_allowed() {
            (self.tell)(Event::SwitchedOff(id));
            return Ok(());
        }
        let content = UNMutableNotificationContent::new();
        content.setTitle(&NSString::from_str(&notice.title));
        content.setSubtitle(&NSString::from_str(&notice.source));
        content.setBody(&NSString::from_str(&notice.body));
        content.setCategoryIdentifier(&self.category(&notice.buttons));
        if !notice.is_silent {
            content.setSound(Some(&UNNotificationSound::defaultSound()));
        }
        // macOS shows one picture, small beside the text and large when the user opens it.
        let picture = notice.image.as_ref().or(notice.icon.as_ref());
        let file =
            picture.and_then(|picture| files::write(&self.app.folder, id, "image", picture));
        if let Some(file) = file {
            let url = NSURL::fileURLWithPath(&NSString::from_str(&file.display().to_string()));
            // SAFETY: there are no options whose types could be wrong.
            let attachment = unsafe {
                UNNotificationAttachment::attachmentWithIdentifier_URL_options_error(
                    &NSString::from_str("image"),
                    &url,
                    None,
                )
            };
            match attachment {
                // macOS takes the file away.
                Ok(attachment) => {
                    content.setAttachments(&NSArray::from_retained_slice(&[attachment]))
                }
                Err(error) => log::warn!("No picture for a notification: {error}"),
            }
        }
        let request = UNNotificationRequest::requestWithIdentifier_content_trigger(
            &NSString::from_str(&identifier(id)),
            &content,
            None,
        );
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner).insert(id);
        let (sender, answer) = channel();
        let block = RcBlock::new(move |error: *mut NSError| {
            // SAFETY: it is null or an error that lives until the block is over.
            let _ = sender.send(unsafe { error.as_ref() }.map(|error| error.to_string()));
        });
        self.center.addNotificationRequest_withCompletionHandler(&request, Some(&block));
        match answer.recv_timeout(MOST_ANSWER) {
            Ok(Some(error)) => {
                take(&self.waiting, id);
                Err(error)
            }
            Ok(None) | Err(_) => Ok(()),
        }
    }

    /// The name of the kind with these buttons.
    fn category(&mut self, buttons: &[String]) -> Retained<NSString> {
        if let Some(category) = self.categories.get(buttons) {
            return category.identifier();
        }
        let actions: Vec<_> = (buttons.iter().enumerate())
            .map(|(index, label)| {
                UNNotificationAction::actionWithIdentifier_title_options(
                    &NSString::from_str(&index.to_string()),
                    &NSString::from_str(label),
                    UNNotificationActionOptions::Foreground,
                )
            })
            .collect();
        let name = NSString::from_str(&format!("sites-{}", self.categories.len()));
        let category =
            UNNotificationCategory::categoryWithIdentifier_actions_intentIdentifiers_options(
                &name,
                &NSArray::from_retained_slice(&actions),
                &NSArray::new(),
                // Otherwise nobody says that the user has closed it.
                UNNotificationCategoryOptions::CustomDismissAction,
            );
        self.categories.insert(buttons.to_vec(), category);
        let all: Vec<_> = self.categories.values().cloned().collect();
        self.center.setNotificationCategories(&NSSet::from_retained_slice(&all));
        name
    }

    fn remove(&self, ids: &[u64]) {
        let names: Vec<_> =
            ids.iter().map(|id| NSString::from_str(&identifier(*id))).collect();
        let names = NSArray::from_retained_slice(&names);
        self.center.removePendingNotificationRequestsWithIdentifiers(&names);
        self.center.removeDeliveredNotificationsWithIdentifiers(&names);
        ids.iter().for_each(|id| files::remove(&self.app.folder, *id));
    }

    pub fn close(&mut self, id: u64) {
        take(&self.waiting, id);
        self.remove(&[id]);
    }

    pub fn close_all(&mut self) {
        let mut waiting = self.waiting.lock().unwrap_or_else(PoisonError::into_inner);
        let all: Vec<u64> = waiting.drain().collect();
        drop(waiting);
        if !all.is_empty() {
            self.remove(&all);
            // macOS does it a moment later, and not at all if the program has ended.
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}
