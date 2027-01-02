/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: the debugger for the scripts of a tab.
//!
//! The browser says which tabs are debugged ([`start`]). From then on each page of the tab gets
//! processes of its own, whose scripts can stand still. All other processes know nothing of this,
//! and a page cannot ask for it.
//!
//! Each of these processes has a pair of channels to the browser, on which nobody else can speak.
//! So what a process says is always about itself, whatever it says. It is not to be believed
//! otherwise.
//!
//! A script that stands still goes on when the browser says so, when the tab shows another page or
//! is closed, and when the browser is gone.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

use serde::{Deserialize, Serialize};
use servo_base::generic_channel::{self, GenericReceiver, GenericSender};
use servo_base::id::WebViewId;

use crate::EventLoopWaker;

/// How many messages wait for the browser. The processes wait when there are more.
const MOST_WAITING: usize = 1000;

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub enum PauseOnExceptions {
    #[default]
    None,
    Uncaught,
    All,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum Action {
    Continue,
    StepInto,
    StepOver,
    StepOut,
}

/// Lines and columns count from 1.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Location {
    pub script: u32,
    pub line: u32,
    pub column: u32,
}

/// From the browser.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub enum Order {
    Break {
        id: u32,
        url: String,
        line: u32,
        column: u32,
        condition: String,
    },
    Clear(u32),
    Exceptions(PauseOnExceptions),
    /// At the next statement.
    Pause,
    Source {
        call: u64,
        script: u32,
    },
    /// Only for the pause with this number.
    Ask {
        call: u64,
        pause: u32,
        question: Question,
    },
    Go {
        pause: u32,
        action: Action,
    },
    /// The tab shows another page. Scripts do not stand still until it comes back.
    Away,
    Back,
    /// For good.
    End,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub enum Question {
    Evaluate { frame: u32, text: String },
    Properties(u32),
}

/// From a page's process.
#[derive(Debug, Deserialize, Serialize)]
pub enum Message {
    Added(Script),
    Placed { breakpoint: u32, location: Location },
    Paused(Pause),
    Resumed,
    Answer { call: u64, result: Result<Answer, String> },
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Script {
    pub id: u32,
    pub url: String,
    pub kind: ScriptKind,
    /// Counts from 0.
    pub start_line: u32,
    pub end_line: u32,
    /// In bytes.
    pub length: u32,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum ScriptKind {
    Script,
    Module,
    /// From an attribute such as `onclick`.
    Handler,
    Eval,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Pause {
    pub number: u32,
    pub reason: Reason,
    /// The breakpoints that were hit.
    pub hits: Vec<u32>,
    pub exception: Option<Remote>,
    pub frames: Vec<Frame>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum Reason {
    Breakpoint,
    Step,
    Pause,
    Statement,
    Exception { uncaught: bool },
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Frame {
    pub function: String,
    pub location: Location,
    pub url: String,
    pub scopes: Vec<(ScopeKind, Remote)>,
    pub this: Remote,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum ScopeKind {
    Local,
    Closure,
    Block,
    Catch,
    With,
    Script,
    Eval,
    Module,
    Global,
}

#[derive(Debug, Deserialize, Serialize)]
pub enum Answer {
    Source(String),
    Value(Remote),
    Thrown(Remote),
    Properties(Vec<Property>),
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub enum Primitive {
    Null,
    Bool(bool),
    Number(f64),
    Text(String),
}

/// A value of a script.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Remote {
    /// What `typeof` says.
    pub kind: String,
    /// Such as "array", or empty.
    pub subtype: String,
    pub class: String,
    pub value: Option<Primitive>,
    pub description: String,
    /// For [`Question::Properties`].
    pub object: Option<u32>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Property {
    pub name: String,
    pub value: Option<Remote>,
    pub get: Option<Remote>,
    pub set: Option<Remote>,
    pub enumerable: bool,
    pub writable: bool,
    pub configurable: bool,
    pub is_internal: bool,
}

/// The end for a page's process.
#[derive(Deserialize, Serialize)]
pub struct Connection {
    /// To do before the first script.
    pub setup: Vec<Order>,
    pub orders: GenericReceiver<Order>,
    pub messages: GenericSender<Message>,
}

/// One page of a debugged tab with its frames and the windows that it has opened. All of its
/// processes are only for it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Session {
    webview: WebViewId,
    number: u64,
}

impl Session {
    pub fn is_of(&self, webview: WebViewId) -> bool {
        self.webview == webview
    }
}

#[derive(Debug)]
pub enum News {
    Message(Message),
    /// The process has ended.
    Gone,
}

/// What a process of the tab has said.
#[derive(Debug)]
pub struct Heard {
    /// A later page has a higher number.
    pub session: u64,
    pub process: u64,
    pub news: News,
}

struct Process {
    session: u64,
    number: u64,
    orders: GenericSender<Order>,
}

struct Tab {
    heard: SyncSender<Heard>,
    /// The orders that later processes need as well.
    setup: Vec<Order>,
    processes: Vec<Process>,
    shown: Option<u64>,
}

static HAS_TABS: AtomicBool = AtomicBool::new(false);
static TABS: LazyLock<Mutex<HashMap<WebViewId, Tab>>> = LazyLock::new(Mutex::default);
static LAST_NUMBER: AtomicU64 = AtomicU64::new(0);

fn tabs() -> MutexGuard<'static, HashMap<WebViewId, Tab>> {
    TABS.lock().unwrap_or_else(PoisonError::into_inner)
}

fn next_number() -> u64 {
    LAST_NUMBER.fetch_add(1, Ordering::Relaxed) + 1
}

/// Debugs what the tab loads from now on. The page that is there has to be loaded again. The
/// browser's event loop is woken when there is something to receive.
pub fn start(webview: WebViewId) -> Receiver<Heard> {
    stop(webview);
    let (heard, receiver) = sync_channel(MOST_WAITING);
    let tab = Tab {
        heard,
        setup: Vec::new(),
        processes: Vec::new(),
        shown: None,
    };
    let mut tabs = tabs();
    tabs.insert(webview, tab);
    HAS_TABS.store(true, Ordering::Release);
    receiver
}

/// Lets all scripts of the tab go on for good.
pub fn stop(webview: WebViewId) {
    if !HAS_TABS.load(Ordering::Acquire) {
        return;
    }
    let mut tabs = tabs();
    if let Some(tab) = tabs.remove(&webview) {
        tab.send(None, |_| true, &Order::End);
    }
    HAS_TABS.store(!tabs.is_empty(), Ordering::Release);
}

/// The browser ends.
pub fn stop_all() {
    if HAS_TABS.swap(false, Ordering::AcqRel) {
        for (_, tab) in tabs().drain() {
            tab.send(None, |_| true, &Order::End);
        }
    }
}

/// Whether the pages that the tab loads get processes of their own for this. This is only one look
/// at a flag while nothing is debugged.
pub fn is_debugged(webview: WebViewId) -> bool {
    HAS_TABS.load(Ordering::Acquire) && tabs().contains_key(&webview)
}

/// For another page of a tab. None if the tab is not debugged.
pub fn new_session(webview: WebViewId) -> Option<Session> {
    is_debugged(webview).then(|| Session {
        webview,
        number: next_number(),
    })
}

/// For another process of a page. None if the tab is not debugged any more.
pub fn connect(session: Session, waker: Box<dyn EventLoopWaker>) -> Option<Connection> {
    let mut tabs = tabs();
    let tab = tabs.get_mut(&session.webview)?;
    let (orders, order_receiver) = generic_channel::channel()?;
    let (messages, message_receiver) = generic_channel::channel::<Message>()?;
    let number = next_number();
    let heard = tab.heard.clone();
    std::thread::Builder::new()
        .name("Debugger".into())
        .spawn(move || forward(session, number, message_receiver, heard, waker))
        .ok()?;
    tab.processes.push(Process {
        session: session.number,
        number,
        orders,
    });
    Some(Connection {
        setup: tab.setup.clone(),
        orders: order_receiver,
        messages,
    })
}

/// Passes on what a process says until it is gone, or says something that cannot be read.
fn forward(
    session: Session,
    process: u64,
    messages: GenericReceiver<Message>,
    heard: SyncSender<Heard>,
    waker: Box<dyn EventLoopWaker>,
) {
    let pass_on = |news| {
        let is_wanted = heard
            .send(Heard {
                session: session.number,
                process,
                news,
            })
            .is_ok();
        waker.wake();
        is_wanted
    };
    while let Ok(message) = messages.recv() {
        if !pass_on(News::Message(message)) {
            // The tab is not debugged any more. The process has been told.
            return;
        }
    }
    if let Some(tab) = tabs().get_mut(&session.webview) {
        tab.processes.retain(|it| it.number != process);
    }
    pass_on(News::Gone);
}

impl Tab {
    fn send(&self, process: Option<u64>, is_meant: impl Fn(&Process) -> bool, order: &Order) {
        let all = self.processes.iter();
        for it in all.filter(|it| process.is_none_or(|number| number == it.number) && is_meant(it)) {
            // One that is gone needs nothing.
            let _ = it.orders.send(order.clone());
        }
    }
}

/// Gives an order to a process of the tab, or else to all of them and to those that are still to
/// come.
pub fn tell(webview: WebViewId, process: Option<u64>, order: Order) {
    let mut tabs = tabs();
    let Some(tab) = tabs.get_mut(&webview) else {
        return;
    };
    tab.send(process, |_| true, &order);
    if process.is_some() {
        return;
    }
    match &order {
        Order::Break { .. } => tab.setup.push(order),
        Order::Clear(gone) => tab
            .setup
            .retain(|it| !matches!(it, Order::Break { id, .. } if id == gone)),
        Order::Exceptions(_) => {
            tab.setup.retain(|it| !matches!(it, Order::Exceptions(_)));
            tab.setup.push(order);
        },
        _ => {},
    }
}

/// Which page the tab shows. None if that is not debugged.
pub fn shown(webview: WebViewId) -> Option<u64> {
    tabs().get(&webview)?.shown
}

/// The tab shows this page now. Those that it has left do not stand still any longer.
pub fn note_shown(webview: WebViewId, session: Option<Session>) {
    if !HAS_TABS.load(Ordering::Acquire) {
        return;
    }
    let mut tabs = tabs();
    let Some(tab) = tabs.get_mut(&webview) else {
        return;
    };
    let session = session.filter(|it| it.is_of(webview)).map(|it| it.number);
    tab.shown = session;
    tab.send(None, |it| Some(it.session) != session, &Order::Away);
    tab.send(None, |it| Some(it.session) == session, &Order::Back);
}

/// The page of the tab is about to be loaded again, for which its scripts have to go on.
pub fn note_reload(webview: WebViewId) {
    if !HAS_TABS.load(Ordering::Acquire) {
        return;
    }
    if let Some(tab) = tabs().get(&webview) {
        tab.send(None, |it| Some(it.session) == tab.shown, &Order::Away);
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use servo_base::id::{PainterId, TEST_NAMESPACE, TEST_WEBVIEW_ID};

    use super::*;

    #[derive(Clone)]
    struct Nobody;

    impl EventLoopWaker for Nobody {
        fn clone_box(&self) -> Box<dyn EventLoopWaker> {
            Box::new(Nobody)
        }

        fn wake(&self) {}
    }

    fn next(connection: &Connection) -> Order {
        connection.orders.recv().unwrap()
    }

    // One test, as the list of tabs is for the whole process.
    #[test]
    fn only_processes_of_the_tab_are_heard_and_told() {
        servo_base::id::PipelineNamespace::install(TEST_NAMESPACE);
        let (tab, other) = (TEST_WEBVIEW_ID, WebViewId::new(PainterId::next()));
        assert!(new_session(tab).is_none());
        let heard = start(tab);
        assert!(is_debugged(tab) && !is_debugged(other));
        assert!(new_session(other).is_none());
        let first = new_session(tab).unwrap();
        assert!(first.is_of(tab) && !first.is_of(other));

        let set = Order::Break {
            id: 1,
            url: "a.js".into(),
            line: 2,
            column: 1,
            condition: String::new(),
        };
        tell(tab, None, set.clone());
        tell(tab, None, Order::Exceptions(PauseOnExceptions::All));
        tell(tab, None, Order::Exceptions(PauseOnExceptions::None));
        let one = connect(first, Box::new(Nobody)).unwrap();
        assert!(matches!(
            one.setup[..],
            [Order::Break { id: 1, .. }, Order::Exceptions(PauseOnExceptions::None)]
        ));
        one.messages.send(Message::Resumed).unwrap();
        let said = heard.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(matches!(said.news, News::Message(Message::Resumed)));

        // Another page comes, and the first one is released.
        note_shown(tab, Some(first));
        assert!(matches!(next(&one), Order::Back));
        let second = new_session(tab).unwrap();
        tell(tab, None, Order::Clear(1));
        assert!(matches!(next(&one), Order::Clear(1)));
        let two = connect(second, Box::new(Nobody)).unwrap();
        assert_eq!(two.setup.len(), 1);
        note_shown(tab, Some(second));
        assert!(matches!(next(&one), Order::Away));
        assert!(matches!(next(&two), Order::Back));
        assert_eq!(shown(tab), Some(second.number));
        note_reload(tab);
        assert!(matches!(next(&two), Order::Away));

        drop(one);
        let said = heard.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(matches!(said.news, News::Gone) && said.session == first.number);

        stop(tab);
        assert!(matches!(next(&two), Order::End));
        assert!(two.orders.recv().is_err(), "a process sees that nobody is there");
        assert!(connect(second, Box::new(Nobody)).is_none() && !is_debugged(tab));
    }
}
