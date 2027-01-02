//! Tries the system's own notifications, for .github/workflows/notifications.yml: shows two, looks
//! for them in the system's list, closes one, and waits for a click on a button of the other. On
//! Windows it clicks itself, as Windows does: through COM, from another process. On GitHub's Macs
//! (feature `quiet`) nobody can click. It leaves nothing.

#[cfg(target_os = "linux")]
fn main() {
    println!("tests/notifications.rs is for Linux");
}

#[cfg(not(target_os = "linux"))]
fn main() {
    use std::sync::mpsc::channel;
    use std::time::Duration;

    use sanderling_notifications::{App, Event, Notice, Notifier, Picture};

    if let Some(arguments) = std::env::args().nth(1) {
        return system::click(&arguments);
    }
    let (sender, events) = channel();
    let app = App {
        name: "Sanderling's test".into(),
        id: "Sanderling.Test".into(),
        folder: std::env::temp_dir().join("sanderling-notifications"),
    };
    let notifier = Notifier::new(app, move |event| {
        println!("{event:?}");
        let _ = sender.send(event);
    });
    let pixels = [200, 30, 30, 255].repeat(64 * 64);
    for id in [1, 2] {
        notifier.show(Notice {
            id,
            title: format!("Title {id} <b>&"),
            body: "Text\nand more".into(),
            source: "example.org".into(),
            icon: Picture::new(64, 64, pixels.clone()),
            buttons: vec!["Yes".into(), "No".into()],
            ..Notice::default()
        });
    }
    // macOS asks the user first, and somebody has to press the button, unless it is `quiet`.
    let wait = Duration::from_secs(if cfg!(windows) { 5 } else { 60 });
    let mut listed = vec![];
    for _ in 0..wait.as_secs() {
        std::thread::sleep(Duration::from_secs(1));
        listed = system::listed();
        if listed.len() == 2 {
            break;
        }
    }
    println!("Listed: {listed:#?}");
    assert_eq!(listed.len(), 2, "the system does not have both");
    assert!(listed.iter().any(|text| text.contains("Title 1") && text.contains("example.org")));

    notifier.close(2);
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(system::listed().len(), 1, "the second one is still there");

    let can_click = !cfg!(feature = "quiet");
    println!("Waiting for a click: {can_click}");
    #[cfg(windows)]
    {
        let arguments = format!("{} 1 1", std::process::id());
        let program = std::env::current_exe().unwrap();
        let status = std::process::Command::new(program).arg(arguments).status().unwrap();
        assert!(status.success());
    }
    let end = std::time::Instant::now() + Duration::from_secs(40);
    let is_clicked = can_click && std::iter::from_fn(|| {
        events.recv_timeout(end.saturating_duration_since(std::time::Instant::now())).ok()
    })
    .any(|event| matches!(event, Event::Clicked(1, _)));
    notifier.close_all();
    std::thread::sleep(Duration::from_secs(1));
    assert!(system::listed().is_empty(), "something is left");
    assert!(is_clicked || !can_click, "nobody told of the click");
    println!("All is well");
}

#[cfg(windows)]
mod system {
    use windows::UI::Notifications::ToastNotificationManager;
    use windows::Win32::System::Com::{
        CLSCTX_LOCAL_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
    };
    use windows::Win32::UI::Notifications::INotificationActivationCallback;
    use windows::core::{GUID, HSTRING};

    /// The activator that the registry names, as Windows finds it.
    const ACTIVATOR: GUID = GUID::from_u128(0x8f1d6c0e_2b57_4b0a_9d53_6a7e41c2f9b8);

    /// Their XML.
    pub fn listed() -> Vec<String> {
        let id = HSTRING::from("Sanderling.Test");
        let list = ToastNotificationManager::History().and_then(|all| all.GetHistoryWithId(&id));
        let list = list.expect("there is no list");
        let text = |toast: windows::UI::Notifications::ToastNotification| {
            toast.Content()?.GetXml().map(|text| text.to_string_lossy())
        };
        list.into_iter().map(|toast| text(toast).unwrap()).collect()
    }

    pub fn click(arguments: &str) {
        // SAFETY: nothing else uses COM here, and the texts live until the calls are over.
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap();
            let activator: INotificationActivationCallback =
                CoCreateInstance(&ACTIVATOR, None, CLSCTX_LOCAL_SERVER).unwrap();
            activator
                .Activate(&HSTRING::from("Sanderling.Test"), &HSTRING::from(arguments), &[])
                .unwrap();
        }
    }
}

#[cfg(target_os = "macos")]
mod system {
    use std::ptr::NonNull;
    use std::sync::mpsc::channel;
    use std::time::Duration;

    use block2::RcBlock;
    use objc2_foundation::NSArray;
    use objc2_user_notifications::{UNNotification, UNUserNotificationCenter};

    pub fn listed() -> Vec<String> {
        let (sender, answer) = channel();
        let block = RcBlock::new(move |list: NonNull<NSArray<UNNotification>>| {
            // SAFETY: it lives until the block is over.
            let list = unsafe { list.as_ref() };
            let texts = (0..list.count()).map(|index| {
                let one = list.objectAtIndex(index);
                let content = one.request().content();
                format!("{} | {} | {}", content.title(), content.subtitle(), content.body())
            });
            let _ = sender.send(texts.collect());
        });
        UNUserNotificationCenter::currentNotificationCenter()
            .getDeliveredNotificationsWithCompletionHandler(&block);
        answer.recv_timeout(Duration::from_secs(5)).unwrap_or_default()
    }

    pub fn click(_: &str) {}
}
