//! Shows notifications the way the system does, and says what the user does with them.
//!
//! Each system has a thread for this, as some take their time. Nothing here waits for it, except
//! [`Notifier::close_all`], which is for the end of the browser.

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;
use std::time::Duration;

#[cfg(target_os = "linux")]
#[path = "linux.rs"]
mod system;
#[cfg(target_os = "macos")]
#[path = "mac.rs"]
mod system;
#[cfg(windows)]
#[path = "windows.rs"]
mod system;
#[cfg(not(target_os = "linux"))]
mod files;

/// How long the system may take to remove everything when the browser ends.
const MOST_END: Duration = Duration::from_secs(2);

/// Who shows them.
#[derive(Clone, Debug)]
pub struct App {
    /// For the user.
    pub name: String,
    /// What the system knows the program by: the name of the desktop entry on Linux, and the
    /// `AppUserModelID` on Windows. macOS takes it from the bundle.
    pub id: String,
    /// Where pictures can lie for the system. Windows and macOS need that.
    pub folder: PathBuf,
}

/// Four bytes for each pixel: red, green, blue and alpha, which the others are not multiplied with.
#[derive(Clone, Debug, PartialEq)]
pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

impl Picture {
    /// None if the size does not fit the pixels.
    pub fn new(width: u32, height: u32, pixels: Vec<u8>) -> Option<Self> {
        let length = (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
        (length > 0 && pixels.len() == length).then_some(Self { width, height, pixels })
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Notice {
    /// Chosen by the caller. One with the number of another takes its place.
    pub id: u64,
    pub title: String,
    pub body: String,
    /// Who it is from, such as the address of a site. The system shows it with the rest, so that
    /// nobody can pass for someone else.
    pub source: String,
    pub icon: Option<Picture>,
    /// A larger one, below the text.
    pub image: Option<Picture>,
    pub buttons: Vec<String>,
    /// Whether it stays until the user has done something with it.
    pub stays: bool,
    pub is_silent: bool,
    /// Whether one that takes the place of another is to be noticed again.
    pub alerts_again: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// With the number of the button, if it was one.
    Clicked(u64, Option<usize>),
    /// It is gone without a click. `by_user` is false if it only was there for long enough.
    Closed { id: u64, by_user: bool },
    /// The system has nothing for this, or it has failed. Whoever asked has to show it.
    Failed(u64),
    /// The user has told the system that the browser may not show any.
    SwitchedOff(u64),
}

enum Order {
    Show(Box<Notice>),
    Close(u64),
    CloseAll(Sender<()>),
}

/// What tells the browser. Each system calls it from threads of its own.
type Tell = std::sync::Arc<dyn Fn(Event) + Send + Sync>;

pub struct Notifier {
    orders: Sender<Order>,
}

impl Notifier {
    /// Does nothing before the first [`Self::show`].
    pub fn new(app: App, tell: impl Fn(Event) + Send + Sync + 'static) -> Self {
        let (orders, receiver) = channel();
        let tell: Tell = std::sync::Arc::new(tell);
        let run = move || run(&app, &receiver, &tell);
        if let Err(error) = thread::Builder::new().name("Notifications".into()).spawn(run) {
            log::warn!("No thread for notifications: {error}");
        }
        Self { orders }
    }

    pub fn show(&self, notice: Notice) {
        let _ = self.orders.send(Order::Show(Box::new(notice)));
    }

    /// Takes it away. Nothing is told about it.
    pub fn close(&self, id: u64) {
        let _ = self.orders.send(Order::Close(id));
    }

    /// Takes all away. Returns when that is done, or after a while.
    pub fn close_all(&self) {
        let (done, is_done) = channel();
        if self.orders.send(Order::CloseAll(done)).is_ok() {
            let _ = is_done.recv_timeout(MOST_END);
        }
    }
}

fn run(app: &App, orders: &Receiver<Order>, tell: &Tell) {
    let mut system: Option<system::System> = None;
    while let Ok(order) = orders.recv() {
        match order {
            Order::Show(notice) => {
                let id = notice.id;
                // One that has gone wrong gets another try with the next notification.
                if system.is_none() {
                    system = match system::System::new(app, tell) {
                        Ok(system) => Some(system),
                        Err(error) => {
                            log::info!("The system shows no notifications: {error}");
                            None
                        }
                    };
                }
                let is_shown = system.as_mut().is_some_and(|system| match system.show(*notice) {
                    Ok(()) => true,
                    Err(error) => {
                        log::warn!("The system did not show a notification: {error}");
                        false
                    }
                });
                if !is_shown {
                    system = None;
                    tell(Event::Failed(id));
                }
            }
            Order::Close(id) => {
                if let Some(system) = &mut system {
                    system.close(id);
                }
            }
            Order::CloseAll(done) => {
                if let Some(system) = &mut system {
                    system.close_all();
                }
                let _ = done.send(());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_have_all_their_pixels() {
        assert!(Picture::new(2, 2, vec![0; 16]).is_some());
        assert!(Picture::new(2, 2, vec![0; 15]).is_none());
        assert!(Picture::new(0, 2, vec![]).is_none());
        assert!(Picture::new(u32::MAX, u32::MAX, vec![0; 16]).is_none());
    }
}
