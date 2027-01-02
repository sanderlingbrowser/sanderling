//! What pages tell screen readers about themselves, and what these can do on pages. One test,
//! because a process can have only one engine.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fmt::Write;
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use servo::accesskit::{
    Action, ActionData, ActionRequest, Node, NodeId, Role, Toggled, TreeId, TreeUpdate,
};
use servo::{
    EmbedderControl, EmbedderControlId, JSValue, LoadStatus, Opts, RenderingContext, Servo,
    ServoBuilder, SoftwareRenderingContext, WebView, WebViewBuilder, WebViewDelegate,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(20);

const PAGE: &str = "<!DOCTYPE html><meta charset=utf-8><title>Shop</title>
<nav aria-label=Main><ul><li><a href='%23a'>Home</a></ul></nav>
<h1>Buy <em>shoes</em></h1><img src='data:,' alt='A red shoe'><img src='data:,' alt=''>
<label for=n>Your name</label><input id=n value=Ann>
<label><input type=checkbox id=c> Gift</label>
<label>Size <select id=z><option>38<option>39</select></label>
<input type=range id=r max=10 value=4 aria-label=Amount>
<input type=password value=secret aria-label=Password>
<button id=b aria-describedby=d onclick='s.textContent=`Bought ${++count}`'>Buy</button>
<span id=d hidden>Costs 5</span><div role=status id=s></div>
<div role=button tabindex=0 id=x aria-expanded=false
 onclick='this.setAttribute(`aria-expanded`, true)'>Custom</div>
<table><caption>Sizes</caption><tr><th>EU<tr><td>38</table>
<div aria-hidden=true>Not said</div><div style='display:none'>Nor this</div>
<div style='visibility:hidden'>Nor that <b style='visibility:visible'>but this</b></div>
<iframe title='A frame' srcdoc='<h2>Inside</h2>'></iframe><script>count = 0</script>";

const EXPECTED: &str = "\
ScrollView
RootWebArea
Navigation 'Main'
Link 'Home'
Heading 'Buy shoes' level=1
Image 'A red shoe'
TextInput 'Your name' value='Ann'
CheckBox 'Gift' False
ComboBox 'Size' value='38' expanded=false
Slider 'Amount' number=4
PasswordInput 'Password' value='••••••'
Button 'Buy' description='Costs 5'
Status
Button 'Custom' expanded=false
Table 'Sizes'
ColumnHeader 'EU'
Cell '38'
Iframe 'A frame'
RootWebArea
Heading 'Inside' level=2
";

#[derive(Default)]
struct Page {
    is_loaded: Cell<bool>,
    /// The parts of the page and its frames, as they arrived.
    trees: RefCell<HashMap<TreeId, Tree>>,
    /// The list of a select that is open.
    list: RefCell<Option<EmbedderControl>>,
}

#[derive(Default)]
struct Tree {
    root: Option<NodeId>,
    focus: Option<NodeId>,
    nodes: HashMap<NodeId, Node>,
}

impl WebViewDelegate for Page {
    fn notify_new_frame_ready(&self, webview: WebView) {
        webview.paint();
    }

    fn notify_load_status_changed(&self, _: WebView, status: LoadStatus) {
        self.is_loaded.set(status == LoadStatus::Complete);
    }

    fn show_embedder_control(&self, _: WebView, control: EmbedderControl) {
        self.list.replace(Some(control));
    }

    fn hide_embedder_control(&self, _: WebView, _: EmbedderControlId) {
        self.list.take();
    }

    fn notify_accessibility_tree_update(&self, _: WebView, update: TreeUpdate) {
        let mut trees = self.trees.borrow_mut();
        let tree = trees.entry(update.tree_id).or_default();
        if let Some(info) = update.tree {
            tree.root = Some(info.root);
        }
        tree.focus = Some(update.focus);
        tree.nodes.extend(update.nodes);
    }
}

impl Page {
    /// All nodes that say something, from top to bottom, with where they are.
    fn nodes(&self, top: TreeId) -> Vec<(TreeId, NodeId, Node)> {
        let trees = self.trees.borrow();
        let mut found = Vec::new();
        let root = trees.get(&top).and_then(|tree| tree.root);
        let mut waiting: Vec<_> = root.map(|root| (top, root)).into_iter().collect();
        while let Some((id, key)) = waiting.pop() {
            let Some(node) = trees[&id].nodes.get(&key) else {
                continue;
            };
            // As accesskit does it.
            if node.is_hidden() {
                continue;
            }
            found.push((id, key, node.clone()));
            waiting.extend(node.children().iter().rev().map(|child| (id, *child)));
            let inner = node.tree_id();
            if let Some((id, root)) =
                inner.and_then(|id| trees.get(&id).and_then(|tree| Some((id, tree.root?))))
            {
                waiting.push((id, root));
            }
        }
        found
    }

    fn outline(&self, top: TreeId) -> String {
        let mut text = String::new();
        for (_, _, node) in self.nodes(top) {
            let role = node.role();
            if matches!(
                role,
                Role::GenericContainer
                    | Role::TextRun
                    | Role::Label
                    | Role::List
                    | Role::ListItem
                    | Role::Emphasis
                    | Role::Strong
                    | Role::Row
                    | Role::RowGroup
                    | Role::Caption
                    | Role::Paragraph
            ) {
                continue;
            }
            let _ = write!(text, "{role:?}");
            if let Some(name) = node.label() {
                let _ = write!(text, " '{name}'");
            }
            if let Some(value) = node.value() {
                let _ = write!(text, " value='{value}'");
            }
            if let Some(number) = node.numeric_value() {
                let _ = write!(text, " number={number}");
            }
            if let Some(level) = node.level() {
                let _ = write!(text, " level={}", level + 1);
            }
            if let Some(toggled) = node.toggled() {
                let _ = write!(text, " {toggled:?}");
            }
            if let Some(is_expanded) = node.is_expanded() {
                let _ = write!(text, " expanded={is_expanded}");
            }
            if let Some(description) = node.description() {
                let _ = write!(text, " description='{description}'");
            }
            text.push('\n');
        }
        text
    }

    fn all_text(&self, top: TreeId) -> String {
        let nodes = self.nodes(top);
        let texts = nodes.iter().filter_map(|(_, _, node)| match node.role() {
            Role::TextRun | Role::Label => node.value().or(node.label()),
            _ => None,
        });
        texts.collect::<Vec<_>>().join("|")
    }

    fn find(&self, top: TreeId, role: Role, name: &str) -> Option<(TreeId, NodeId, Node)> {
        self.nodes(top)
            .into_iter()
            .find(|(_, _, node)| node.role() == role && node.label().unwrap_or_default() == name)
    }
}

struct Browser {
    servo: Servo,
}

impl Browser {
    fn wait_until(&self, done: impl Fn() -> bool) -> bool {
        let deadline = Instant::now() + TIMEOUT;
        while !done() {
            if Instant::now() > deadline {
                return false;
            }
            self.servo.spin_event_loop();
            thread::sleep(Duration::from_millis(1));
        }
        true
    }

    fn text(&self, webview: &WebView, script: &str) -> String {
        let answer = Rc::new(RefCell::new(None));
        let slot = answer.clone();
        webview.evaluate_javascript(format!("String({script})"), move |result| {
            *slot.borrow_mut() = Some(result);
        });
        assert!(self.wait_until(|| answer.borrow().is_some()), "{script}");
        match answer.take() {
            Some(Ok(JSValue::String(text))) => text,
            other => panic!("{script}: {other:?}"),
        }
    }

    fn ask(&self, target: &(TreeId, NodeId, Node), action: Action, data: Option<ActionData>) {
        self.servo.forward_accessibility_action(ActionRequest {
            action,
            target_tree: target.0,
            target_node: target.1,
            data,
        });
    }
}

#[test]
fn pages_say_what_they_are() {
    let context = Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(800, 600)).unwrap());
    // Page processes with `SANDERLING_PROCESSES`, and the browser as `SANDERLING_CONTENT_PROGRAM`.
    let mut preferences = sanderling::engine::preferences(false);
    preferences.accessibility_enabled = true;
    let servo = ServoBuilder::default()
        .opts(Opts {
            multiprocess: std::env::var_os("SANDERLING_PROCESSES").is_some(),
            ..Opts::default()
        })
        .preferences(preferences)
        .build();
    let browser = Browser { servo };
    let page = Rc::new(Page::default());
    let html = PAGE.replace('\n', " ");
    let webview = WebViewBuilder::new(&browser.servo, context as Rc<dyn RenderingContext>)
        .delegate(page.clone())
        .url(Url::parse(&format!("data:text/html,{html}")).unwrap())
        .build();
    webview.show();
    assert!(browser.wait_until(|| page.is_loaded.get()), "loading");
    for _ in 0..50 {
        browser.servo.spin_event_loop();
        thread::sleep(Duration::from_millis(1));
    }
    // It costs nothing as long as nobody asks.
    assert!(page.trees.borrow().is_empty());

    let top = webview.set_accessibility_active(true).unwrap();
    browser.wait_until(|| page.outline(top) == EXPECTED);
    similar(&page.outline(top), EXPECTED);
    let text = page.all_text(top);
    assert!(text.contains("but this"), "{text}");
    for hidden in ["Not said", "Nor th", "secret"] {
        assert!(!text.contains(hidden), "{text}");
    }

    // Each part has its place on the page.
    let button = page.find(top, Role::Button, "Buy").unwrap();
    let place = button.2.bounds().expect("a place");
    assert!(place.width() > 10.0 && place.height() > 10.0, "{place:?}");

    // What screen readers do is what the mouse and the keys do.
    browser.ask(&button, Action::Click, None);
    let has_bought = || page.all_text(top).contains("Bought 1");
    assert!(browser.wait_until(has_bought), "{}", page.all_text(top));

    let check = page.find(top, Role::CheckBox, "Gift").unwrap();
    browser.ask(&check, Action::Click, None);
    let is_checked = || {
        page.find(top, Role::CheckBox, "Gift")
            .is_some_and(|(_, _, node)| node.toggled() == Some(Toggled::True))
    };
    assert!(browser.wait_until(is_checked), "{}", page.outline(top));

    let custom = page.find(top, Role::Button, "Custom").unwrap();
    browser.ask(&custom, Action::Click, None);
    let is_expanded = || page.outline(top).contains("'Custom' expanded=true");
    assert!(browser.wait_until(is_expanded), "{}", page.outline(top));

    // The list of a select is the browser's.
    for (action, is_open) in [
        (Action::Expand, true),
        (Action::Collapse, false),
        (Action::Click, true),
    ] {
        let size = page.find(top, Role::ComboBox, "Size").unwrap();
        browser.ask(&size, action, None);
        let has_changed = || {
            page.list.borrow().is_some() == is_open
                && page
                    .outline(top)
                    .contains(&format!("'Size' value='38' expanded={is_open}"))
        };
        assert!(browser.wait_until(has_changed), "{}", page.outline(top));
    }

    // Where one line of text ends and another begins.
    let breaks_lines = |role, name| {
        let (_, _, node) = page.find(top, role, name).unwrap();
        node.is_line_breaking_object()
    };
    assert!(breaks_lines(Role::Heading, "Buy shoes"));
    assert!(breaks_lines(Role::Cell, "38"));
    assert!(!breaks_lines(Role::Link, "Home"));
    assert!(!breaks_lines(Role::Button, "Buy"));

    let slider = page.find(top, Role::Slider, "Amount").unwrap();
    browser.ask(
        &slider,
        Action::SetValue,
        Some(ActionData::NumericValue(9.0)),
    );
    let has_moved = || page.outline(top).contains("'Amount' number=9");
    assert!(browser.wait_until(has_moved), "{}", page.outline(top));
    assert_eq!(browser.text(&webview, "r.value"), "9");

    let name = page.find(top, Role::TextInput, "Your name").unwrap();
    browser.ask(&name, Action::Focus, None);
    let has_focus = || page.trees.borrow()[&name.0].focus == Some(name.1);
    assert!(browser.wait_until(has_focus), "the focus");
    assert_eq!(browser.text(&webview, "document.activeElement.id"), "n");

    // Changes by scripts arrive too, and what is gone is no longer told.
    browser.text(&webview, "(n.value = 'Bob', b.remove())");
    let has_changed = || {
        let outline = page.outline(top);
        outline.contains("value='Bob'") && !outline.contains("'Buy'")
    };
    assert!(browser.wait_until(has_changed), "{}", page.outline(top));
}

#[track_caller]
fn similar(found: &str, expected: &str) {
    assert!(found == expected, "found:\n{found}\nexpected:\n{expected}");
}
