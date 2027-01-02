/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: scripts that stand still for the browser's developer tools. Only the processes of a
//! debugged tab have this, see `embedder_traits::debugging`.
//!
//! While a script stands still, its thread does nothing but answer questions about it. A thread of
//! its own listens to the browser, so that it is also heard while a script runs for long.

use std::cell::Cell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use crossbeam_channel::{Receiver, Sender, unbounded};
use embedder_traits::debugging::{
    self as browser, Answer, Connection, Message, Question, ScopeKind, ScriptKind,
};
use js::context::JSContext;
use js::debug::{self as engine, Host, Nudge};
use log::error;
use script_bindings::isolated_world::in_world;
use servo_base::generic_channel::{GenericReceiver, GenericSender};

use crate::messaging::{CommonScriptMsg, ScriptEventLoopSender};
use crate::runtime::script_runtime::ScriptThreadEventCategory;
use crate::tasks::task_source::TaskSourceName;

/// Has the next runtime of this thread debugged.
pub(crate) fn start(connection: Connection, script_thread: ScriptEventLoopSender) {
    let (to_pause, questions) = unbounded();
    let shared = Arc::new(Shared {
        orders: Mutex::default(),
        has_orders: AtomicBool::new(false),
        sources: Mutex::default(),
        is_away: AtomicBool::new(false),
        is_over: AtomicBool::new(false),
        pause: AtomicU32::new(0),
        ending: AtomicU32::new(0),
        nudge: OnceLock::new(),
        to_pause,
    });
    let Connection { setup, orders, messages } = connection;
    let listener = Listener { shared: shared.clone(), messages: messages.clone(), script_thread };
    setup.into_iter().for_each(|order| listener.take(order));
    let thread = std::thread::Builder::new().name("Debugger".into());
    if let Err(error) = thread.spawn(move || listener.listen(orders)) {
        // Nobody could let a script go on.
        return error!("Could not start the debugger: {error}");
    }
    engine::use_for_next_runtime(Box::new(PageHost {
        shared,
        messages,
        questions,
        last_pause: Cell::new(0),
    }));
}

struct Shared {
    orders: Mutex<Vec<engine::Order>>,
    has_orders: AtomicBool,
    sources: Mutex<HashMap<u32, engine::ScriptText>>,
    /// The tab shows another page.
    is_away: AtomicBool,
    is_over: AtomicBool,
    /// The number of the pause, or 0.
    pause: AtomicU32,
    /// The number of the pause that is to end, and what is evaluated in it with it. Conditions of
    /// breakpoints are evaluated between pauses, and go on.
    ending: AtomicU32,
    nudge: OnceLock<Nudge>,
    to_pause: Sender<ForPause>,
}

enum ForPause {
    /// Something in [`Shared`] has changed.
    Look,
    Ask { call: u64, pause: u32, question: Question },
    Go { pause: u32, action: engine::Action },
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Shared {
    fn is_released(&self) -> bool {
        self.is_away.load(Ordering::SeqCst) || self.is_over.load(Ordering::SeqCst)
    }
}

/// What listens to the browser.
struct Listener {
    shared: Arc<Shared>,
    messages: GenericSender<Message>,
    script_thread: ScriptEventLoopSender,
}

impl Listener {
    fn listen(self, orders: GenericReceiver<browser::Order>) {
        while let Ok(order) = orders.recv() {
            let is_over = matches!(order, browser::Order::End);
            self.take(order);
            if is_over {
                return;
            }
        }
        // The browser is gone.
        self.take(browser::Order::End);
    }

    fn answer(&self, call: u64, result: Result<Answer, String>) {
        let _ = self.messages.send(Message::Answer { call, result });
    }

    fn take(&self, order: browser::Order) {
        use browser::Order;
        let shared = &*self.shared;
        match order {
            Order::Break { id, url, line, column, condition } => {
                self.order(engine::Order::Break { id, file: url, line, column, condition });
            },
            Order::Clear(id) => self.order(engine::Order::Clear(id)),
            Order::Exceptions(mode) => self.order(engine::Order::Exceptions(match mode {
                browser::PauseOnExceptions::None => engine::PauseOnExceptions::None,
                browser::PauseOnExceptions::Uncaught => engine::PauseOnExceptions::Uncaught,
                browser::PauseOnExceptions::All => engine::PauseOnExceptions::All,
            })),
            Order::Pause => self.order(engine::Order::Pause),
            Order::Source { call, script } => {
                let source = lock(&shared.sources).get(&script).cloned();
                let source = source.map(|text| Answer::Source(text.get()));
                self.answer(call, source.ok_or_else(|| "No script for id".into()));
            },
            Order::Ask { call, pause, question } => {
                if shared.pause.load(Ordering::SeqCst) == pause {
                    let _ = shared.to_pause.send(ForPause::Ask { call, pause, question });
                } else {
                    self.answer(call, Err(NOT_PAUSED.into()));
                }
            },
            Order::Go { pause, action } => {
                if shared.pause.load(Ordering::SeqCst) != pause {
                    return;
                }
                let action = match action {
                    browser::Action::Continue => engine::Action::Continue,
                    browser::Action::StepInto => engine::Action::StepInto,
                    browser::Action::StepOver => engine::Action::StepOver,
                    browser::Action::StepOut => engine::Action::StepOut,
                };
                shared.ending.store(pause, Ordering::SeqCst);
                let _ = shared.to_pause.send(ForPause::Go { pause, action });
                self.nudge();
            },
            Order::Away => {
                shared.is_away.store(true, Ordering::SeqCst);
                self.release();
            },
            Order::Back => shared.is_away.store(false, Ordering::SeqCst),
            Order::End => {
                shared.is_over.store(true, Ordering::SeqCst);
                self.order(engine::Order::ClearAll);
                self.order(engine::Order::Exceptions(engine::PauseOnExceptions::None));
                self.release();
                lock(&shared.sources).clear();
            },
        }
    }

    fn release(&self) {
        let _ = self.shared.to_pause.send(ForPause::Look);
        self.nudge();
    }

    fn nudge(&self) {
        if let Some(nudge) = self.shared.nudge.get() {
            nudge.nudge();
        }
    }

    /// Has the script thread do something, whether it stands still, runs a script or waits.
    fn order(&self, order: engine::Order) {
        lock(&self.shared.orders).push(order);
        self.shared.has_orders.store(true, Ordering::SeqCst);
        if self.shared.nudge.get().is_none() {
            // It does all before its first script.
            return;
        }
        self.release();
        let task = task!(do_orders_of_debugger: move || {
            engine::serve();
        });
        let _ = self.script_thread.send(CommonScriptMsg::Task(
            ScriptThreadEventCategory::ScriptEvent,
            Box::new(task),
            None,
            TaskSourceName::DOMManipulation,
        ));
    }
}

const NOT_PAUSED: &str = "Can only perform operation while paused.";

struct PageHost {
    shared: Arc<Shared>,
    messages: GenericSender<Message>,
    questions: Receiver<ForPause>,
    last_pause: Cell<u32>,
}

impl PageHost {
    /// Whether the browser has heard it.
    fn say(&self, message: Message) -> bool {
        self.messages.send(message).is_ok()
    }
}

impl Host for PageHost {
    #[expect(unsafe_code)]
    fn is_wanted(&self) -> bool {
        if self.shared.is_over.load(Ordering::SeqCst) {
            return false;
        }
        let Some(cx) = js::rust::Runtime::get() else {
            return false;
        };
        // SAFETY: the engine asks this from within a script, as it does with a native function.
        let cx = unsafe { JSContext::from_ptr(cx) };
        // The scripts of extensions and of the developer tools themselves are in other worlds.
        !in_world(&cx)
    }

    fn orders(&self) -> Vec<engine::Order> {
        match self.shared.has_orders.load(Ordering::Relaxed) {
            true => {
                let mut orders = lock(&self.shared.orders);
                self.shared.has_orders.store(false, Ordering::SeqCst);
                std::mem::take(&mut *orders)
            },
            false => Vec::new(),
        }
    }

    fn added(&self, script: engine::Script) {
        lock(&self.shared.sources).insert(script.id, script.text);
        self.say(Message::Added(browser::Script {
            id: script.id,
            url: script.file,
            kind: match script.kind {
                engine::ScriptKind::Script => ScriptKind::Script,
                engine::ScriptKind::Module => ScriptKind::Module,
                engine::ScriptKind::Handler => ScriptKind::Handler,
                engine::ScriptKind::Eval => ScriptKind::Eval,
            },
            start_line: script.start_line,
            end_line: script.end_line,
            length: script.length as u32,
        }));
    }

    fn placed(&self, breakpoint: u32, location: engine::Location) {
        let location = to_location(location);
        self.say(Message::Placed { breakpoint, location });
    }

    fn paused(&self, pause: &mut dyn engine::Pause) -> engine::Action {
        if self.shared.is_released() {
            return engine::Action::Ignore;
        }
        let number = self.last_pause.get().wrapping_add(1).max(1);
        self.last_pause.set(number);
        let exception = pause.exception().map(to_remote);
        let frames = pause.frames().into_iter().map(to_frame).collect();
        let about = browser::Pause {
            number,
            reason: match pause.reason() {
                engine::Reason::Breakpoint => browser::Reason::Breakpoint,
                engine::Reason::Step => browser::Reason::Step,
                engine::Reason::Pause => browser::Reason::Pause,
                engine::Reason::Statement => browser::Reason::Statement,
                engine::Reason::Exception { uncaught } => browser::Reason::Exception { uncaught },
            },
            hits: pause.hits().to_vec(),
            exception,
            frames,
        };
        // Before the browser hears of the pause, as it may answer at once.
        self.shared.pause.store(number, Ordering::SeqCst);
        let mut action = engine::Action::Continue;
        // Without a browser nobody would let the script go on.
        if self.say(Message::Paused(about)) {
            action = self.stand_still(number, pause);
        }
        self.shared.pause.store(0, Ordering::SeqCst);
        self.say(Message::Resumed);
        action
    }

    fn stops_evaluation(&self) -> bool {
        let pause = self.shared.pause.load(Ordering::SeqCst);
        self.shared.is_released() ||
            (pause != 0 && self.shared.ending.load(Ordering::SeqCst) == pause)
    }

    fn started(&self, nudge: Nudge) {
        let _ = self.shared.nudge.set(nudge);
    }
}

impl PageHost {
    fn stand_still(&self, number: u32, pause: &mut dyn engine::Pause) -> engine::Action {
        loop {
            // The listener sets this first and then sends something, so none is missed.
            if self.shared.is_released() {
                return engine::Action::Continue;
            }
            let Ok(next) = self.questions.recv() else {
                return engine::Action::Continue;
            };
            match next {
                ForPause::Look => pause.serve(),
                ForPause::Go { pause, action } if pause == number => return action,
                ForPause::Go { .. } => {},
                ForPause::Ask { call, pause: meant, .. } if meant != number => {
                    self.say(Message::Answer { call, result: Err(NOT_PAUSED.into()) });
                },
                ForPause::Ask { call, question, .. } => {
                    let result = match question {
                        Question::Evaluate { frame, text } => {
                            Ok(match pause.evaluate(frame as usize, &text) {
                                Ok(value) => Answer::Value(to_remote(value)),
                                Err(thrown) => Answer::Thrown(to_remote(thrown)),
                            })
                        },
                        Question::Properties(object) => pause.properties(object).map(|found| {
                            Answer::Properties(found.into_iter().map(to_property).collect())
                        }),
                    };
                    self.say(Message::Answer { call, result });
                },
            }
        }
    }
}

fn to_location(location: engine::Location) -> browser::Location {
    let engine::Location { script, line, column } = location;
    browser::Location { script, line, column }
}

fn to_frame(frame: engine::CallFrame) -> browser::Frame {
    let kind = |kind| match kind {
        engine::ScopeKind::Local => ScopeKind::Local,
        engine::ScopeKind::Closure => ScopeKind::Closure,
        engine::ScopeKind::Block => ScopeKind::Block,
        engine::ScopeKind::Catch => ScopeKind::Catch,
        engine::ScopeKind::With => ScopeKind::With,
        engine::ScopeKind::Script => ScopeKind::Script,
        engine::ScopeKind::Eval => ScopeKind::Eval,
        engine::ScopeKind::Module => ScopeKind::Module,
        engine::ScopeKind::Global => ScopeKind::Global,
    };
    let scopes = frame.scopes.into_iter();
    browser::Frame {
        function: frame.function,
        location: to_location(frame.location),
        url: frame.file,
        scopes: scopes.map(|(of, object)| (kind(of), to_remote(object))).collect(),
        this: to_remote(frame.this),
    }
}

fn to_property(property: engine::Property) -> browser::Property {
    browser::Property {
        name: property.name,
        value: property.value.map(to_remote),
        get: property.get.map(to_remote),
        set: property.set.map(to_remote),
        enumerable: property.enumerable,
        writable: property.writable,
        configurable: property.configurable,
        is_internal: property.is_internal,
    }
}

fn to_remote(value: engine::Remote) -> browser::Remote {
    browser::Remote {
        kind: value.kind.into(),
        subtype: value.subtype.into(),
        class: value.class,
        value: value.value.map(|value| match value {
            engine::Primitive::Null => browser::Primitive::Null,
            engine::Primitive::Bool(value) => browser::Primitive::Bool(value),
            engine::Primitive::Number(value) => browser::Primitive::Number(value),
            engine::Primitive::Text(value) => browser::Primitive::Text(value),
        }),
        description: value.description,
        object: value.object,
    }
}
