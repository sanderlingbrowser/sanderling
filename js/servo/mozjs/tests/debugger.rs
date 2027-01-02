/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at http://mozilla.org/MPL/2.0/. */

//! Scripts that stand still for a debugger.

use std::cell::RefCell;
use std::ptr;
use std::rc::Rc;

use mozjs::debug::{
    use_for_next_runtime, Action, Host, Location, Nudge, Order, Pause, PauseOnExceptions,
    Primitive, Property, Reason, Remote, Script, ScopeKind,
};
use mozjs::jsapi::OnNewGlobalHookOption;
use mozjs::jsval::UndefinedValue;
use mozjs::rooted;
use mozjs::rust::wrappers2::JS_NewGlobalObject;
use mozjs::rust::{evaluate_script, CompileOptionsWrapper};
use mozjs::rust::{JSEngine, RealmOptions, Runtime, SIMPLE_GLOBAL_CLASS};

#[derive(Default)]
struct State {
    orders: Vec<Order>,
    scripts: Vec<(String, u32, String)>,
    placed: Vec<(u32, u32)>,
    /// What each pause came to.
    seen: Vec<String>,
    /// What to do at the pauses, the last one first. After that, scripts go on.
    actions: Vec<Action>,
    is_foreign: bool,
}

#[derive(Clone, Default)]
struct Tester(Rc<RefCell<State>>);

fn text(value: &Remote) -> String {
    value.description.clone()
}

fn find<'a>(properties: &'a [Property], name: &str) -> &'a Property {
    let found = properties.iter().find(|p| p.name == name);
    found.unwrap_or_else(|| panic!("no {name} in {properties:?}"))
}

impl Host for Tester {
    fn is_wanted(&self) -> bool {
        !self.0.borrow().is_foreign
    }

    fn orders(&self) -> Vec<Order> {
        std::mem::take(&mut self.0.borrow_mut().orders)
    }

    fn added(&self, script: Script) {
        let text = script.text.get();
        assert_eq!(text.len(), script.length);
        self.0.borrow_mut().scripts.push((script.file, script.start_line, text));
    }

    fn placed(&self, breakpoint: u32, location: Location) {
        self.0.borrow_mut().placed.push((breakpoint, location.line));
    }

    fn paused(&self, pause: &mut dyn Pause) -> Action {
        let frames = pause.frames();
        let top = &frames[0];
        let mut line = format!("{:?} {}:{}", pause.reason(), top.function, top.location.line);
        if let Some(thrown) = pause.exception() {
            line = format!("{line} {}", text(&thrown).lines().next().unwrap());
        }
        if top.function == "hold" {
            // What the page has put into its prototypes does not count for variables.
            assert_eq!(text(&pause.evaluate(0, "secret + constructor").unwrap()), "7");
            // Not a name for each of the elements.
            let bytes = pause.evaluate(0, "bytes").unwrap();
            let inside = pause.properties(bytes.object.unwrap()).unwrap();
            assert!(inside.len() < 3000 && text(find(&inside, "3").value.as_ref().unwrap()) == "9", "{}", inside.len());
        }
        if top.function == "own" {
            assert_eq!(text(&pause.evaluate(0, "[1].map(() => this.v)[0]").unwrap()), "31");
        }
        if top.function == "strict" {
            assert_eq!(text(&pause.evaluate(0, "typeof this").unwrap()), "undefined");
        }
        if top.function == "Early" {
            assert!(text(&pause.evaluate(0, "this").unwrap_err()).starts_with("ReferenceError"));
        }
        if top.function == "arrow" {
            assert_eq!(text(&pause.evaluate(0, "this.v").unwrap()), "32");
        }
        if top.function == "add" && pause.reason() == Reason::Breakpoint {
            assert_eq!(pause.hits(), [7]);
            assert_eq!(top.scopes[0].0, ScopeKind::Local);
            assert_eq!(top.scopes.last().unwrap().0, ScopeKind::Global);
            let locals = pause.properties(top.scopes[0].1.object.unwrap()).unwrap();
            assert_eq!(find(&locals, "a").value.as_ref().unwrap().value, Some(Primitive::Number(2.)));
            let list = find(&locals, "list").value.clone().unwrap();
            assert_eq!((list.subtype, &*list.description), ("array", "Array(2)"));
            let inside = pause.properties(list.object.unwrap()).unwrap();
            assert_eq!(text(find(&inside, "1").value.as_ref().unwrap()), "two");
            assert!(find(&inside, "[[Prototype]]").is_internal);
            // Nothing of the page's runs only because somebody looks.
            let object = pause.evaluate(0, "({ get x() { throw 1 } })").unwrap();
            let inside = pause.properties(object.object.unwrap()).unwrap();
            assert!(find(&inside, "x").value.is_none() && find(&inside, "x").get.is_some());
            assert_eq!(text(&pause.evaluate(0, "a + b").unwrap()), "5");
            assert_eq!(text(&pause.evaluate(1, "outside").unwrap()), "10");
            assert!(text(&pause.evaluate(0, "nothing").unwrap_err()).starts_with("ReferenceError"));
            assert!(pause.properties(999_999).is_err());
        }
        let mut state = self.0.borrow_mut();
        state.seen.push(line);
        state.actions.pop().unwrap_or(Action::Continue)
    }

    fn stops_evaluation(&self) -> bool {
        false
    }

    fn started(&self, _: Nudge) {}
}

const PAGE: &str = "function add(a, b) {
    const list = [1, 'two'];
    const sum = a + b;
    return sum;
}
const outside = 10;
let total = 0;
for (let i = 2; i < 4; i++) {
    total += add(i, 3);
}
try { throw new Error('caught'); } catch {}
eval('total');
total";

// One test, as an engine can be started only once.
#[test]
fn scripts_stand_still() {
    let tester = Tester::default();
    use_for_next_runtime(Box::new(tester.clone()));
    let engine = JSEngine::init().unwrap();
    let mut runtime = Runtime::new(engine.handle());
    let context = runtime.cx();
    unsafe {
        rooted!(&in(context) let global = JS_NewGlobalObject(
            context,
            &SIMPLE_GLOBAL_CLASS,
            ptr::null_mut(),
            OnNewGlobalHookOption::FireOnNewGlobalHook,
            &*RealmOptions::default(),
        ));
        let mut run = |script: &str, line: u32| {
            rooted!(&in(context) let mut rval = UndefinedValue());
            let options = CompileOptionsWrapper::new(&context, c"page.html".to_owned(), line);
            let result = evaluate_script(context, global.handle(), script, rval.handle_mut(), options);
            result.is_ok().then(|| rval.get().is_int32().then(|| rval.get().to_int32()))
        };
        let state = &tester.0;
        let seen = || std::mem::take(&mut state.borrow_mut().seen);

        // The script starts in line 21 of the page, so `const sum` is in line 23.
        state.borrow_mut().orders = vec![
            Order::Break { id: 7, file: "page.html".into(), line: 23, column: 1, condition: "a == 2".into() },
            Order::Break { id: 8, file: "other.html".into(), line: 23, column: 1, condition: String::new() },
            Order::Exceptions(PauseOnExceptions::All),
        ];
        state.borrow_mut().actions = vec![Action::StepOut, Action::StepOver];
        assert_eq!(run(PAGE, 21), Some(Some(11)));
        let seen_now = seen();
        assert_eq!(seen_now[..2], ["Breakpoint add:23", "Step add:24"]);
        // It is outside after the step, and the breakpoint's condition does not hold a second time.
        assert!(seen_now[2].starts_with("Step ") && !seen_now[2].contains("add"), "{seen_now:?}");
        assert!(seen_now[3].starts_with("Exception { uncaught: false }") && seen_now[3].ends_with("Error: caught"));
        assert_eq!(seen_now.len(), 4, "{seen_now:?}");
        {
            let state = state.borrow();
            assert_eq!(state.placed, [(7, 23)]);
            // What was only evaluated for the debugger is not among them.
            assert_eq!(state.scripts[0], ("page.html".into(), 20, PAGE.into()));
            assert_eq!(state.scripts[1], (String::new(), 0, "total".into()));
            assert_eq!(state.scripts.len(), 2);
        }

        // Another script of the page further down does not get the breakpoint.
        state.borrow_mut().orders = vec![Order::Exceptions(PauseOnExceptions::Uncaught)];
        assert_eq!(run("try { throw 1 } catch {}\n5", 61), Some(Some(5)));
        assert!(seen().is_empty());
        assert_eq!(state.borrow().placed.len(), 1);
        assert_eq!(run("throw new TypeError('lost')", 71), None);
        assert_eq!(seen().len(), 1);

        // Those that come later get it, and it can be taken away.
        assert_eq!(run("debugger;\nfunction second() {}\nadd(2, 3)", 91), Some(Some(5)));
        let seen_now = seen();
        assert!(seen_now[0].starts_with("Statement") && seen_now[0].ends_with(":91"), "{seen_now:?}");
        assert_eq!(seen_now[1..], ["Breakpoint add:23"]);
        state.borrow_mut().orders = vec![Order::ClearAll, Order::Pause];
        assert_eq!(run("add(2, 3)", 95), Some(Some(5)));
        assert_eq!(seen().len(), 1);

        let script = "var set = 0; Object.defineProperty(Object.prototype, 'secret', { set() { set++ }, get() { return 0 }, configurable: true });
(function hold() { const secret = 5, constructor = 2, bytes = new Uint8Array(5e6); bytes[3] = 9; debugger })();
delete Object.prototype.secret;
class Late {} class Early extends Late { constructor() { debugger; super() } } new Early;
({ v: 31, own() { debugger } }).own();
({ v: 32, own2() { const arrow = () => { debugger; return this }; arrow() } }).own2();
(function strict() { 'use strict'; debugger })(); set";
        assert_eq!(run(script, 101), Some(Some(0)));
        assert_eq!(seen().len(), 5);

        // Scripts that are not the page's.
        state.borrow_mut().is_foreign = true;
        let count = state.borrow().scripts.len();
        assert_eq!(run("debugger; 3", 1), Some(Some(3)));
        assert!(seen().is_empty() && state.borrow().scripts.len() == count);
    }
}
