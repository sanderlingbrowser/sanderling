//! The element inspector: the page's tree, and the styles of what is chosen in it, all of which can
//! be changed. The tree here is a copy of what the page has said, and follows its changes.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;

use serde_json::{Value, json};
use vello_cpu::kurbo::{Point, Rect};
use winit::event::KeyEvent;
use winit::keyboard::{Key, NamedKey};

use super::ui::{
    BAR, BG, BLUE, CHOSEN, Context, GOLD, HOVER, Hits, INK, MINT, MUTED, Paint, RED, ROW, RULE,
    SMALL, Scroll, Split, TEXT, Tool, Typed, VIOLET, button, toolbar, type_into,
};
use crate::canvas::Color;
use crate::inspect::{Answer, Event};
use crate::keys;
use crate::text_field::TextField;

const INDENT: f64 = 12.;
/// Deeper than this the tree goes straight down, so that something can still be read.
const DEEPEST: usize = 40;
/// A page can be as large as it likes. What is beyond this does not show.
const MOST_NODES: usize = 200_000;

/// These have no end tag.
const VOID: [&str; 13] = [
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "source", "track", "wbr",
];

const ELEMENT: u64 = 1;
const TEXT_NODE: u64 = 3;
const COMMENT: u64 = 8;
const DOCUMENT: u64 = 9;
const DOCTYPE: u64 = 10;
const FRAGMENT: u64 = 11;

#[derive(Debug, Default)]
struct Node {
    parent: u64,
    kind: u64,
    name: String,
    value: String,
    attributes: Vec<(String, String)>,
    /// How many children there are, also if they are not known yet.
    count: usize,
    /// Shadow roots first. None if they have not been asked for.
    children: Option<Vec<u64>>,
    roots: Vec<u64>,
    /// For a frame, how to ask for the page in it.
    frame: Option<String>,
    is_open: bool,
}

#[derive(Default)]
struct Tree {
    nodes: HashMap<u64, Node>,
    root: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Row {
    node: u64,
    depth: usize,
    /// Whether it is the line with the end tag.
    is_end: bool,
}

fn text_of(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}

impl Tree {
    /// Takes in a node as the page has described it, and all below it.
    fn add(&mut self, value: &Value, parent: u64) -> Option<u64> {
        let id = value["nodeId"].as_u64()?;
        if self.nodes.len() >= MOST_NODES && !self.nodes.contains_key(&id) {
            return None;
        }
        let kind = value["nodeType"].as_u64().unwrap_or_default();
        let local = value["localName"].as_str().filter(|name| !name.is_empty());
        let name = local.or(value["nodeName"].as_str()).unwrap_or_default().to_owned();
        let pairs = value["attributes"].as_array();
        let attributes = pairs.map_or_default(|list| {
            list.chunks_exact(2).map(|pair| (text_of(&pair[0]), text_of(&pair[1]))).collect()
        });
        let roots: Vec<u64> = (value["shadowRoots"].as_array().into_iter().flatten())
            .filter_map(|root| self.add(root, id))
            .collect();
        let children = value["children"].as_array().map(|children| {
            children.iter().filter_map(|child| self.add(child, id)).collect::<Vec<_>>()
        });
        // As in Chrome, the element at the top of a document can also say which frame it is in.
        let holds_frame = matches!(&*name, "iframe" | "frame");
        let frame = value["frameId"].as_str().filter(|_| holds_frame).map(str::to_owned);
        let count = value["childNodeCount"].as_u64().unwrap_or_default() as usize;
        let node = self.nodes.entry(id).or_default();
        // It may be known with children that this description leaves out.
        if children.is_some() {
            node.children = children;
        }
        *node = Node {
            parent,
            kind,
            name,
            value: text_of(&value["nodeValue"]),
            attributes,
            count,
            children: node.children.take(),
            roots,
            frame,
            is_open: node.is_open,
        };
        Some(id)
    }

    fn set_children(&mut self, parent: u64, nodes: &Value) {
        let Some(list) = nodes.as_array() else { return };
        let before = match self.nodes.get_mut(&parent) {
            Some(node) => node.children.take().unwrap_or_default(),
            None => return,
        };
        let children: Vec<u64> = list.iter().filter_map(|child| self.add(child, parent)).collect();
        let stays: HashSet<u64> = children.iter().copied().collect();
        if let Some(node) = self.nodes.get_mut(&parent) {
            node.count = children.len();
            node.children = Some(children);
        }
        for gone in before.into_iter().filter(|id| !stays.contains(id)) {
            // It may have moved to another place already.
            if self.nodes.get(&gone).is_some_and(|node| node.parent == parent) {
                self.remove(gone);
            }
        }
    }

    fn remove(&mut self, id: u64) {
        let mut due = vec![id];
        while let Some(id) = due.pop() {
            if let Some(node) = self.nodes.remove(&id) {
                due.extend(node.children.into_iter().flatten().chain(node.roots));
            }
        }
    }

    /// The text of an element that has nothing else in it and fits beside its tags.
    fn only_text(&self, node: &Node) -> Option<(u64, &str)> {
        let [child] = node.children.as_deref()? else { return None };
        let text = self.nodes.get(child).filter(|it| it.kind == TEXT_NODE)?;
        let is_short = node.roots.is_empty() && text.value.len() <= 100 && !text.value.trim().contains('\n');
        is_short.then_some((*child, text.value.trim()))
    }

    fn can_open(&self, node: &Node) -> bool {
        (node.count > 0 || !node.roots.is_empty() || node.frame.is_some())
            && self.only_text(node).is_none()
    }

    fn rows(&self) -> Vec<Row> {
        let mut rows = Vec::new();
        let Some(root) = self.root.and_then(|root| self.nodes.get(&root)) else {
            return rows;
        };
        let children = root.children.as_deref().unwrap_or_default();
        // Not by calling itself: pages can be nested deeper than the stack.
        let mut due: Vec<Row> = (children.iter().rev())
            .map(|node| Row { node: *node, depth: 0, is_end: false })
            .collect();
        while let Some(row) = due.pop() {
            let Some(node) = self.nodes.get(&row.node) else { continue };
            rows.push(row);
            if row.is_end || !node.is_open || !self.can_open(node) {
                continue;
            }
            if node.kind == ELEMENT {
                due.push(Row { is_end: true, ..row });
            }
            let children = node.children.iter().flatten().rev().chain(node.roots.iter().rev());
            due.extend(children.map(|child| Row { node: *child, depth: row.depth + 1, is_end: false }));
        }
        rows
    }
}

/// What an answer is for.
#[derive(Clone, Debug)]
enum Reply {
    Document(u64),
    /// The page in a frame.
    Frame(u64),
    Children(u64),
    /// The nodes around one, which is then chosen.
    Path(u64),
    Styles(u64),
    Computed(u64),
    Box(u64),
    Listeners(u64),
    Found(String),
    FoundNode,
    /// A new rule.
    Rule(u64),
    Copy,
    /// Something was changed. Only a failure is of interest.
    Changed,
}

type Inbox = Rc<RefCell<Vec<(Reply, Answer)>>>;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Side {
    Styles,
    Computed,
    Layout,
    Listeners,
}

const SIDES: [(&str, Side); 4] = [
    ("Styles", Side::Styles),
    ("Computed", Side::Computed),
    ("Layout", Side::Layout),
    ("Events", Side::Listeners),
];

#[derive(Clone, Debug, Default, PartialEq)]
struct Property {
    name: String,
    value: String,
    is_important: bool,
    is_disabled: bool,
    is_overridden: bool,
    is_unknown: bool,
    is_not_inherited: bool,
    /// Only the start of it is known, so it must not be written back.
    is_cut: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Style {
    /// None for a title between styles.
    id: Option<String>,
    selector: String,
    sheet: String,
    around: Vec<String>,
    properties: Vec<Property>,
}

fn style_of(value: &Value) -> (Option<String>, Vec<Property>) {
    let list = value["cssProperties"].as_array().into_iter().flatten();
    let is = |it: &Value, name: &str| it[name].as_bool().unwrap_or_default();
    let properties = list.map(|it| Property {
        name: text_of(&it["name"]),
        value: text_of(&it["value"]),
        is_important: is(it, "important"),
        is_disabled: is(it, "disabled"),
        is_overridden: is(it, "overridden"),
        is_unknown: !it["parsedOk"].as_bool().unwrap_or(true),
        is_not_inherited: is(it, "isNotInherited"),
        is_cut: is(it, "isCut"),
    });
    (value["styleSheetId"].as_str().map(str::to_owned), properties.collect())
}

/// The last part of a stylesheet's address.
fn short_sheet(sheet: &str) -> String {
    let path = sheet.split(['?', '#']).next().unwrap_or_default();
    let last = path.trim_end_matches('/').rsplit('/').next().unwrap_or_default();
    if last.is_empty() { sheet.to_owned() } else { last.to_owned() }
}

fn styles_in(value: &Value) -> Vec<Style> {
    let mut styles = Vec::new();
    let title = |text: String| Style { selector: text, ..Style::default() };
    let inline = |value: &Value| {
        let (id, properties) = style_of(value);
        id.map(|id| Style { id: Some(id), selector: "element.style".into(), properties, ..Style::default() })
    };
    let rules = |value: &Value| -> Vec<Style> {
        let list = value.as_array().into_iter().flatten().map(|it| &it["rule"]);
        list.map(|rule| {
            let (id, properties) = style_of(&rule["style"]);
            let around = rule["around"].as_array().into_iter().flatten().map(text_of).collect();
            Style {
                id,
                selector: text_of(&rule["selectorList"]["text"]),
                sheet: short_sheet(rule["sheet"].as_str().unwrap_or_default()),
                around,
                properties,
            }
        })
        .collect()
    };
    styles.extend(inline(&value["inlineStyle"]));
    styles.extend(rules(&value["matchedCSSRules"]));
    for pseudo in value["pseudoElements"].as_array().into_iter().flatten() {
        styles.push(title(format!("::{}", pseudo["pseudoType"].as_str().unwrap_or_default())));
        styles.extend(rules(&pseudo["matches"]));
    }
    for from in value["inherited"].as_array().into_iter().flatten() {
        let inline = inline(&from["inlineStyle"]).into_iter();
        let all: Vec<Style> = inline
            .chain(rules(&from["matchedCSSRules"]))
            .filter(|style| style.properties.iter().any(|it| !it.is_not_inherited))
            .collect();
        if !all.is_empty() {
            styles.push(title(format!("Inherited from {}", from["nodeName"].as_str().unwrap_or_default())));
            styles.extend(all);
        }
    }
    styles
}

/// The text of a style for the page. What is switched off is in comments.
fn css_text(properties: &[Property]) -> String {
    let mut text = String::new();
    for property in properties {
        let important = if property.is_important { " !important" } else { "" };
        let declaration = format!("{}: {}{important};", property.name, property.value);
        if !property.is_disabled {
            text += &declaration;
        } else if !declaration.contains("*/") {
            text += &format!("/* {declaration} */");
        }
        text.push(' ');
    }
    text
}

/// Changes the number around a position in a text, such as the 12 of `1px 12px`. Returns the new
/// text, and where the number ends in it.
fn turn_number(text: &str, position: usize, by: f64) -> Option<(String, usize)> {
    let is_part = |c: char| c.is_ascii_digit() || c == '.';
    let before = &text[..position.min(text.len())];
    let start = before.len() - before.chars().rev().take_while(|c| is_part(*c)).count();
    let end = start + text[start..].chars().take_while(|c| is_part(*c)).count();
    // The cursor may be in the unit.
    let (start, end) = if start == end {
        let end = before.rfind(is_part)? + 1;
        let digits = before[..end].chars().rev().take_while(|c| is_part(*c)).count();
        if !before[end..].chars().all(|c| c.is_ascii_alphabetic() || c == '%') {
            return None;
        }
        (end - digits, end)
    } else {
        (start, end)
    };
    let is_after_word = text[..start].ends_with(|c: char| c.is_alphanumeric() || c == '#' || c == '_');
    if is_after_word {
        return None;
    }
    let is_negative = text[..start].ends_with('-');
    let start = start - usize::from(is_negative);
    let number: f64 = text[start..end].parse().ok()?;
    let new = ((number + by) * 1000.).round() / 1000.;
    let new = new.to_string();
    let cursor = start + new.len();
    Some((format!("{}{new}{}", &text[..start], &text[end..]), cursor))
}

/// Reads a colour that a script or a stylesheet gives, for the small square before it.
fn color_in(value: &str) -> Option<Color> {
    let value = value.trim();
    let is_name = value.chars().all(|c| c.is_ascii_alphabetic());
    let is_color = value.starts_with('#') || value.starts_with("rgb") || value.starts_with("hsl") || is_name;
    if !is_color || value.len() > 60 {
        return None;
    }
    let color = vello_cpu::color::parse_color(value).ok()?;
    Some(color.to_alpha_color())
}

#[derive(Clone, Debug, PartialEq)]
enum Part {
    Name,
    Value,
}

/// What is being typed.
#[derive(Clone, Debug, PartialEq)]
enum Edit {
    /// An attribute with its value, or a new one.
    Attribute(u64, Option<String>),
    Text(u64),
    /// The property of a style. One past the last is a new one.
    Property { style: String, index: usize, part: Part },
    Selector(String),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Focus {
    Tree,
    Search,
    Filter,
    Edit,
}

#[derive(Clone, Debug, PartialEq)]
enum Hit {
    Pick,
    Search,
    CopyHtml,
    CopySelector,
    Row(Row),
    Arrow(u64),
    Attribute(u64, String),
    TextOf(u64),
    Side(Side),
    Filter,
    NewRule,
    Toggle { style: String, index: usize },
    Name { style: String, index: usize },
    Value { style: String, index: usize },
    /// The end of a style, for a new property.
    Add(String),
    Selector(String),
    Copy(String),
    Field,
}

#[derive(Debug, Default)]
struct Boxes {
    /// Left, top, right and bottom of each: margin, border, padding, content.
    sides: [[f64; 4]; 4],
}

pub(super) struct Elements {
    tree: Tree,
    rows: Vec<Row>,
    chosen: Option<u64>,
    /// A node to show once the tree has it, after the frames around it.
    awaited: VecDeque<u64>,
    side: Side,
    /// The node that they are of, which may not be the chosen one for a moment.
    styles: Vec<Style>,
    computed: Vec<(String, String)>,
    boxes: Option<Boxes>,
    listeners: Vec<(String, String, bool)>,
    search: TextField,
    /// What was searched for last, how much was found, and which of that shows.
    found: Option<(String, String, usize, usize)>,
    filter: TextField,
    edit: Option<(Edit, TextField, Rect)>,
    focus: Focus,
    wants_pick: bool,
    is_picking: bool,
    message: Option<String>,
    split: Split,
    scroll: Scroll,
    side_scroll: Scroll,
    tree_area: Rect,
    side_area: Rect,
    hits: Hits<Hit>,
    hover: Option<Point>,
    highlighted: Option<u64>,
    /// Whether to bring the chosen row into view with the next drawing.
    shows_chosen: bool,
    /// Where a text box was pressed. The place in the text is found while drawing.
    pressed_at: Option<f64>,
    is_shown: bool,
    /// How often the page was asked for all of it. Only the last answer counts.
    loads: u64,
    /// Whether the page has changed so that the styles may be old.
    is_stale: bool,
    is_changed: bool,
    inbox: Inbox,
}

impl Elements {
    pub(super) fn new() -> Self {
        Self {
            tree: Tree::default(),
            rows: Vec::new(),
            chosen: None,
            awaited: VecDeque::new(),
            side: Side::Styles,
            styles: Vec::new(),
            computed: Vec::new(),
            boxes: None,
            listeners: Vec::new(),
            search: TextField::default(),
            found: None,
            filter: TextField::default(),
            edit: None,
            focus: Focus::Tree,
            wants_pick: false,
            is_picking: false,
            message: None,
            split: Split::new(0.55),
            scroll: Scroll::default(),
            side_scroll: Scroll::default(),
            tree_area: Rect::ZERO,
            side_area: Rect::ZERO,
            hits: Hits::default(),
            hover: None,
            highlighted: None,
            shows_chosen: false,
            pressed_at: None,
            is_shown: false,
            loads: 0,
            is_stale: false,
            is_changed: true,
            inbox: Inbox::default(),
        }
    }

    // Asking

    fn ask(&self, context: &Context, method: &str, params: Value, reply: Reply) {
        let inbox = self.inbox.clone();
        context.ask(method, params, move |answer| inbox.borrow_mut().push((reply, answer)));
    }

    fn load(&mut self, context: &Context) {
        self.loads += 1;
        self.tree = Tree::default();
        self.rows.clear();
        self.chosen = None;
        self.edit = None;
        self.found = None;
        self.message = None;
        self.highlighted = None;
        self.clear_side();
        self.is_changed = true;
        self.ask(context, "DOM.getDocument", json!({ "depth": 3 }), Reply::Document(self.loads));
    }

    fn clear_side(&mut self) {
        self.styles.clear();
        self.computed.clear();
        self.listeners.clear();
        self.boxes = None;
    }

    fn choose(&mut self, node: u64, context: &Context) {
        if self.chosen != Some(node) {
            self.clear_side();
            self.side_scroll = Scroll::default();
        }
        self.chosen = Some(node);
        self.shows_chosen = true;
        self.is_changed = true;
        self.load_side(context);
    }

    fn load_side(&mut self, context: &Context) {
        self.is_stale = false;
        let Some(node) = self.chosen else { return };
        let kind = self.tree.nodes.get(&node).map_or(0, |node| node.kind);
        if !matches!(kind, ELEMENT | TEXT_NODE) {
            return self.clear_side();
        }
        let (method, reply) = match self.side {
            Side::Styles => ("CSS.getMatchedStylesForNode", Reply::Styles(node)),
            Side::Computed => ("CSS.getComputedStyleForNode", Reply::Computed(node)),
            Side::Layout => ("DOM.getBoxModel", Reply::Box(node)),
            Side::Listeners => ("DOM.getListenerTypes", Reply::Listeners(node)),
        };
        self.ask(context, method, json!({ "nodeId": node }), reply);
    }

    /// Opens or closes a node.
    fn set_open(&mut self, id: u64, is_open: bool, context: &Context) {
        let Some(node) = self.tree.nodes.get_mut(&id) else { return };
        node.is_open = is_open;
        self.is_changed = true;
        if is_open {
            self.fetch(id, context);
        }
        self.rows = self.tree.rows();
    }

    /// Asks for the children of an open node that are not here yet.
    fn fetch(&mut self, id: u64, context: &Context) {
        let Some(node) = self.tree.nodes.get(&id) else { return };
        if node.children.is_some() {
            return;
        }
        if let Some(frame) = &node.frame {
            let params = json!({ "frameId": frame, "depth": 3 });
            self.ask(context, "DOM.getDocument", params, Reply::Frame(id));
        } else if node.count > 0 {
            let params = json!({ "nodeId": id, "depth": 1 });
            self.ask(context, "DOM.describeNode", params, Reply::Children(id));
        }
    }

    /// Shows a node that may not be in the tree yet.
    fn reveal(&mut self, id: u64, context: &Context) {
        self.awaited = VecDeque::from([id]);
        self.reveal_next(context);
    }

    fn reveal_next(&mut self, context: &Context) {
        if let Some(id) = self.awaited.front() {
            self.ask(context, "DOM.getNodePath", json!({ "nodeId": id }), Reply::Path(*id));
        }
    }

    /// Opens all around a node, and chooses it.
    fn open_to(&mut self, id: u64, context: &Context) {
        let mut at = id;
        while let Some(parent) = self.tree.nodes.get(&at).map(|node| node.parent) {
            let Some(node) = self.tree.nodes.get_mut(&parent) else { break };
            node.is_open = true;
            at = parent;
        }
        self.awaited.pop_front();
        if !self.awaited.is_empty() {
            // It is a frame, and the next one is in it.
            let is_here = self.tree.nodes.get(&id).is_some_and(|node| node.children.is_some());
            self.set_open(id, true, context);
            if is_here {
                self.reveal_next(context);
            }
            return;
        }
        self.rows = self.tree.rows();
        // A short text shows in the line of its element.
        let is_row = self.rows.iter().any(|row| row.node == id);
        let parent = self.tree.nodes.get(&id).map(|node| node.parent);
        self.choose(if is_row { id } else { parent.unwrap_or(id) }, context);
    }

    // Answers

    fn hear(&mut self, context: &Context) {
        let answers = self.inbox.take();
        for (reply, answer) in answers {
            self.is_changed = true;
            match answer {
                Ok(value) => self.take(reply, value, context),
                Err(failure) => match reply {
                    Reply::Path(_) => self.awaited.clear(),
                    // Nothing that the user has done.
                    Reply::Document(_) | Reply::Frame(_) | Reply::Children(_) => {}
                    Reply::Styles(_) | Reply::Computed(_) | Reply::Listeners(_) => self.clear_side(),
                    Reply::Box(_) => self.boxes = None,
                    _ => self.message = Some(failure.message),
                },
            }
        }
    }

    fn take(&mut self, reply: Reply, value: Value, context: &Context) {
        let is_chosen = |node| self.chosen == Some(node);
        match reply {
            Reply::Document(load) if load != self.loads => {}
            Reply::Document(_) => {
                self.tree = Tree::default();
                self.tree.root = self.tree.add(&value["root"], 0);
                let ids: Vec<u64> = self.tree.nodes.keys().copied().collect();
                for id in ids {
                    let Some(node) = self.tree.nodes.get_mut(&id) else { continue };
                    node.is_open = matches!(node.name.as_str(), "html" | "body");
                }
                self.rows = self.tree.rows();
                if self.awaited.is_empty() {
                    self.choose_body(context);
                } else {
                    self.reveal_next(context);
                }
            }
            Reply::Frame(id) => {
                let document = self.tree.add(&value["root"], id);
                if let (Some(document), Some(node)) = (document, self.tree.nodes.get_mut(&id)) {
                    node.children = Some(vec![document]);
                    node.count = 1;
                    if let Some(inside) = self.tree.nodes.get_mut(&document) {
                        inside.is_open = true;
                    }
                }
                self.rows = self.tree.rows();
                self.reveal_next(context);
            }
            Reply::Children(id) => {
                self.tree.set_children(id, &value["node"]["children"]);
                self.rows = self.tree.rows();
            }
            Reply::Path(id) => {
                let path = value["path"].as_array().cloned().unwrap_or_default();
                for described in &path {
                    let Some(known) = described["nodeId"].as_u64() else { continue };
                    let parent = self.tree.nodes.get(&known).map_or(0, |node| node.parent);
                    self.tree.add(described, parent);
                }
                if self.tree.nodes.contains_key(&id) {
                    self.open_to(id, context);
                }
            }
            Reply::Styles(node) if is_chosen(node) => {
                // The user is still typing into the old ones.
                if !matches!(self.edit, Some((Edit::Property { .. } | Edit::Selector(_), ..))) {
                    self.styles = styles_in(&value);
                }
            }
            Reply::Computed(node) if is_chosen(node) => {
                let list = value["computedStyle"].as_array().into_iter().flatten();
                self.computed = list.map(|it| (text_of(&it["name"]), text_of(&it["value"]))).collect();
                self.computed.sort();
            }
            Reply::Box(node) if is_chosen(node) => {
                let model = &value["model"];
                let quad = |name: &str| {
                    let at = |index: usize| model[name][index].as_f64().unwrap_or_default();
                    [at(0), at(1), at(4), at(5)]
                };
                let sides = [quad("margin"), quad("border"), quad("padding"), quad("content")];
                self.boxes = Some(Boxes { sides });
            }
            Reply::Listeners(node) if is_chosen(node) => {
                let list = value["listeners"].as_array().into_iter().flatten();
                let is_capture = |it: &Value| it["useCapture"].as_bool().unwrap_or_default();
                self.listeners =
                    list.map(|it| (text_of(&it["type"]), text_of(&it["nodeName"]), is_capture(it))).collect();
                self.listeners.sort();
            }
            Reply::Styles(_) | Reply::Computed(_) | Reply::Box(_) | Reply::Listeners(_) => {}
            Reply::Found(query) => {
                let count = value["resultCount"].as_u64().unwrap_or_default() as usize;
                self.found = Some((query, text_of(&value["searchId"]), count, 0));
                self.show_found(context);
            }
            Reply::FoundNode => {
                if let Some(node) = value["nodeIds"][0].as_u64() {
                    self.reveal(node, context);
                }
            }
            Reply::Rule(node) if is_chosen(node) => self.load_side(context),
            Reply::Rule(_) => {}
            Reply::Copy => {
                let text = value["outerHTML"].as_str().or(value["selector"].as_str());
                context.copy(text.unwrap_or_default());
                self.message = Some("Copied".into());
            }
            Reply::Changed => self.is_stale = true,
        }
    }

    fn choose_body(&mut self, context: &Context) {
        let mut named = self.tree.nodes.iter().filter(|(_, node)| node.name == "body");
        let body = named.next().map(|(id, _)| *id);
        if let Some(body) = body.or(self.rows.first().map(|row| row.node)) {
            self.choose(body, context);
        }
    }

    fn show_found(&mut self, context: &Context) {
        let Some((_, id, count, index)) = &self.found else { return };
        if *count > 0 {
            let params = json!({ "searchId": id, "fromIndex": index, "toIndex": index + 1 });
            self.ask(context, "DOM.getSearchResults", params, Reply::FoundNode);
        }
    }

    fn find(&mut self, is_back: bool, context: &Context) {
        let query = self.search.text().to_owned();
        if query.trim().is_empty() {
            self.found = None;
            return;
        }
        match &mut self.found {
            Some((last, _, count, index)) if *last == query && *count > 0 => {
                let step = if is_back { *count - 1 } else { 1 };
                *index = (*index + step) % *count;
                self.show_found(context);
            }
            _ => {
                let params = json!({ "query": query });
                self.ask(context, "DOM.performSearch", params, Reply::Found(query));
            }
        }
    }

    // Editing

    fn start(&mut self, edit: Edit, text: &str) {
        let mut field = TextField::default();
        field.set(text);
        field.select_all();
        self.edit = Some((edit, field, Rect::ZERO));
        self.focus = Focus::Edit;
        self.is_changed = true;
    }

    fn style(&self, id: &str) -> Option<&Style> {
        self.styles.iter().find(|style| style.id.as_deref() == Some(id))
    }

    fn style_mut(&mut self, id: &str) -> Option<&mut Style> {
        self.styles.iter_mut().find(|style| style.id.as_deref() == Some(id))
    }

    fn write_style(&mut self, id: &str, properties: &[Property], context: &Context) {
        if properties.iter().any(|property| property.is_cut) {
            self.message = Some("A value in this rule is too long to be changed here".into());
            return;
        }
        let edits = json!([{ "styleSheetId": id, "text": css_text(properties) }]);
        // A style and its node are of the same document, and the node says which that is.
        let params = json!({ "edits": edits, "nodeId": self.chosen });
        self.ask(context, "CSS.setStyleTexts", params, Reply::Changed);
    }

    /// Shows on the page what is being typed as the value of a property.
    fn preview(&mut self, context: &Context) {
        let Some((Edit::Property { style, index, part: Part::Value }, field, _)) = &self.edit else {
            return;
        };
        let (style, index, value) = (style.clone(), *index, field.text().to_owned());
        let Some(mut properties) = self.style(&style).map(|style| style.properties.clone()) else {
            return;
        };
        if let Some(property) = properties.get_mut(index)
            && !value.trim().is_empty()
        {
            set_value(property, &value);
            self.write_style(&style, &properties, context);
        }
    }

    /// Ends editing. Tab goes on with what comes next.
    fn finish(&mut self, goes_on: bool, context: &Context) {
        let Some((edit, field, _)) = self.edit.take() else { return };
        self.focus = Focus::Tree;
        self.is_changed = true;
        let text = field.text().to_owned();
        match edit {
            Edit::Attribute(node, name) => {
                let params = json!({ "nodeId": node, "name": name, "text": text });
                if name.is_some() || !text.trim().is_empty() {
                    self.ask(context, "DOM.setAttributesAsText", params, Reply::Changed);
                }
            }
            Edit::Text(node) => {
                let params = json!({ "nodeId": node, "value": text });
                self.ask(context, "DOM.setNodeValue", params, Reply::Changed);
            }
            Edit::Selector(style) => {
                let params = json!({ "styleSheetId": style, "selector": text, "nodeId": self.chosen });
                self.ask(context, "CSS.setRuleSelector", params, Reply::Changed);
            }
            Edit::Property { style: id, index, part: Part::Name } => {
                let Some(style) = self.style_mut(&id) else { return };
                // The whole declaration may have been pasted or typed.
                let (name, value) = match text.split_once(':') {
                    Some((name, value)) => (name, Some(value.trim_end_matches(';'))),
                    None => (text.as_str(), None),
                };
                let name = name.trim().to_owned();
                if name.is_empty() {
                    if index < style.properties.len() {
                        style.properties.remove(index);
                        let properties = style.properties.clone();
                        self.write_style(&id, &properties, context);
                    }
                    return;
                }
                if index >= style.properties.len() {
                    style.properties.push(Property::default());
                }
                let index = index.min(style.properties.len() - 1);
                let property = &mut style.properties[index];
                property.name = name;
                if let Some(value) = value {
                    set_value(property, value);
                }
                let property = property.clone();
                if property.value.is_empty() || value.is_none() && goes_on {
                    let edit = Edit::Property { style: id, index, part: Part::Value };
                    self.start(edit, &value_of(&property));
                } else {
                    let properties = style.properties.clone();
                    self.write_style(&id, &properties, context);
                }
            }
            Edit::Property { style: id, index, part: Part::Value } => {
                let Some(style) = self.style_mut(&id) else { return };
                if index >= style.properties.len() {
                    return;
                }
                if text.trim().is_empty() {
                    style.properties.remove(index);
                } else {
                    set_value(&mut style.properties[index], &text);
                }
                let (properties, count) = (style.properties.clone(), style.properties.len());
                self.write_style(&id, &properties, context);
                if goes_on {
                    let next = (index + 1).min(count);
                    let name = properties.get(next).map_or("", |property| &property.name).to_owned();
                    self.start(Edit::Property { style: id, index: next, part: Part::Name }, &name);
                }
            }
        }
    }

    fn cancel(&mut self, context: &Context) {
        let Some((edit, ..)) = self.edit.take() else { return };
        self.focus = Focus::Tree;
        self.is_changed = true;
        if let Edit::Property { style: id, .. } = edit {
            // A new one without a value goes, and a preview is taken back.
            if let Some(style) = self.style_mut(&id) {
                style.properties.retain(|property| !property.value.is_empty());
                let properties = style.properties.clone();
                self.write_style(&id, &properties, context);
            }
        }
    }

    // Drawing

    fn draw_edit(&mut self, g: &mut Paint, place: Rect) {
        let is_focused = self.focus == Focus::Edit;
        let Some((_, field, at)) = &mut self.edit else { return };
        *at = place;
        if let Some(x) = self.pressed_at.take() {
            let position = Paint::position(g.fonts, field, place, g.scale, x);
            field.move_to(position, false);
        }
        g.field(field, place, "", is_focused);
        self.hits.add(place, Hit::Field);
    }

    fn draw_tree(&mut self, g: &mut Paint, area: Rect) {
        self.tree_area = area;
        self.scroll.fit(self.rows.len() as f64 * ROW + 8., area.height());
        if std::mem::take(&mut self.shows_chosen)
            && let Some(index) = self.rows.iter().position(|row| Some(row.node) == self.chosen)
        {
            let start = index as f64 * ROW;
            if start < self.scroll.offset || start + ROW * 2. > self.scroll.offset + area.height() {
                self.scroll.offset = (start - area.height() / 3.).max(0.);
                self.scroll.fit(self.scroll.length, area.height());
            }
        }
        if self.rows.is_empty() {
            g.label("Waiting for the page…", area.x0 + 14., area.y0 + 24., TEXT, MUTED);
            return;
        }
        let shown = self.scroll.rows(ROW, self.rows.len());
        let rows: Vec<(usize, Row)> = shown.clone().zip(self.rows[shown].iter().copied()).collect();
        g.canvas.clip(crate::strip::scaled(area, g.scale));
        for (index, row) in rows {
            let y = area.y0 + 4. + index as f64 * ROW - self.scroll.offset;
            let place = Rect::new(area.x0, y, area.x1 - 8., y + ROW);
            self.hits.add(place, Hit::Row(row));
            let is_hovered = self.hover.is_some_and(|hover| place.contains(hover));
            if self.chosen == Some(row.node) {
                g.fill(place, CHOSEN);
            } else if is_hovered {
                g.fill(place, HOVER);
            }
            self.draw_row(g, row, place);
        }
        g.canvas.unclip();
        g.scrollbar(area, &self.scroll);
    }

    fn draw_row(&mut self, g: &mut Paint, row: Row, place: Rect) {
        let Some(node) = self.tree.nodes.get(&row.node) else { return };
        let x = place.x0 + 18. + row.depth.min(DEEPEST) as f64 * INDENT;
        let end = place.x1;
        // Writes a piece, and returns where the next one goes.
        let put = |g: &mut Paint, text: &str, x: f64, color: Color| {
            if x >= end { x } else { g.cell(text, Rect::new(x, place.y0, end, place.y1), TEXT, color) }
        };
        if row.is_end {
            put(g, &format!("</{}>", node.name), x, VIOLET);
            return;
        }
        let can_open = self.tree.can_open(node);
        if can_open {
            g.arrow(Point::new(x - 8., place.center().y), node.is_open, MUTED);
        }
        let (is_open, id) = (node.is_open, row.node);
        match node.kind {
            ELEMENT => {}
            TEXT_NODE => {
                let text = node.value.split_whitespace().collect::<Vec<_>>().join(" ");
                let edited = self.edit.as_ref().is_some_and(|(edit, ..)| *edit == Edit::Text(id));
                if edited {
                    return self.draw_edit(g, Rect::new(x - 4., place.y0 - 4., end, place.y1 + 4.));
                }
                let stop = put(g, &format!("\"{text}\""), x, INK);
                self.hits.add(Rect::new(x, place.y0, stop, place.y1), Hit::TextOf(id));
                return;
            }
            COMMENT => {
                put(g, &format!("<!--{}-->", node.value), x, MUTED);
                return;
            }
            DOCTYPE => {
                put(g, &format!("<!DOCTYPE {}>", node.name), x, MUTED);
                return;
            }
            DOCUMENT | FRAGMENT => {
                let name = if node.kind == DOCUMENT { "#document" } else { "#shadow-root" };
                put(g, name, x, MUTED);
                if can_open {
                    self.hits.add(Rect::new(x - 16., place.y0, x, place.y1), Hit::Arrow(id));
                }
                return;
            }
            _ => {
                put(g, &node.name, x, MUTED);
                return;
            }
        }
        let name = node.name.clone();
        let only = self.tree.only_text(node).map(|(id, text)| (id, text.to_owned()));
        // Pages can put thousands of attributes on an element, but only so many fit.
        let attributes: Vec<_> = node.attributes.iter().take(60).cloned().collect();
        let mut x = put(g, &format!("<{name}"), x, VIOLET);
        let start = x;
        for (attribute, value) in attributes {
            if x >= end - 8. {
                break;
            }
            x += 7.;
            let wanted = Edit::Attribute(id, Some(attribute.clone()));
            if self.edit.as_ref().is_some_and(|(edit, ..)| *edit == wanted) {
                let field = Rect::new(x - 4., place.y0 - 4., (x + 260.).min(end), place.y1 + 4.);
                self.draw_edit(g, field);
                x = field.x1;
                continue;
            }
            let from = x;
            x = put(g, &attribute, x, GOLD);
            if !value.is_empty() {
                x = put(g, "=\"", x, MUTED);
                // Long ones would push all others out of the line.
                let room = Rect::new(x, place.y0, end.min(x + 280.), place.y1);
                if room.width() > 8. {
                    x = g.cell(&value, room, TEXT, BLUE);
                }
                x = put(g, "\"", x, MUTED);
            }
            self.hits.add(Rect::new(from, place.y0, x, place.y1), Hit::Attribute(id, attribute));
        }
        let new = Edit::Attribute(id, None);
        if self.edit.as_ref().is_some_and(|(edit, ..)| *edit == new) {
            let field = Rect::new(x + 4., place.y0 - 4., (x + 230.).min(end), place.y1 + 4.);
            self.draw_edit(g, field);
            x = field.x1;
        }
        x = put(g, ">", x.max(start), VIOLET);
        let only_is_none = only.is_none();
        if let Some((text, value)) = only {
            if self.edit.as_ref().is_some_and(|(edit, ..)| *edit == Edit::Text(text)) {
                self.draw_edit(g, Rect::new(x, place.y0 - 4., end, place.y1 + 4.));
                return;
            }
            let from = x;
            x = put(g, &value, x, INK);
            self.hits.add(Rect::new(from, place.y0, x, place.y1), Hit::TextOf(text));
            put(g, &format!("</{name}>"), x, VIOLET);
        } else if can_open && !is_open {
            put(g, &format!("…</{name}>"), x, VIOLET);
        }
        if !can_open && only_is_none && !VOID.contains(&name.as_str()) {
            put(g, &format!("</{name}>"), x, VIOLET);
        }
        if can_open {
            let x = place.x0 + 18. + row.depth.min(DEEPEST) as f64 * INDENT;
            self.hits.add(Rect::new(x - 16., place.y0, x, place.y1), Hit::Arrow(id));
        }
    }

    fn draw_side(&mut self, g: &mut Paint, area: Rect) {
        let (bar, rest) = toolbar(g, area);
        let mut x = area.x0 + 4.;
        for (title, side) in SIDES {
            let is_chosen = self.side == side;
            let place = button(g, title, x, bar, if is_chosen { INK } else { MUTED });
            if is_chosen {
                g.block(place.x0 + 6., bar.y1 - 2., place.width() - 12., 2., MINT);
            }
            self.hits.add(place, Hit::Side(side));
            x = place.x1;
        }
        self.side_area = rest;
        let list = if matches!(self.side, Side::Styles | Side::Computed) && rest.height() > 60. {
            let is_new = self.side == Side::Styles;
            let end = rest.x1 - if is_new { 72. } else { 8. };
            let place = Rect::new(rest.x0 + 8., rest.y0 + 4., end, rest.y0 + 31.);
            if self.focus == Focus::Filter
                && let Some(x) = self.pressed_at.take()
            {
                let position = Paint::position(g.fonts, &self.filter, place, g.scale, x);
                self.filter.move_to(position, false);
            }
            g.field(&self.filter, place, "Filter", self.focus == Focus::Filter);
            self.hits.add(place, Hit::Filter);
            if is_new {
                let line = Rect::new(place.x1, place.y0, rest.x1, place.y1);
                let place = button(g, "+ Rule", place.x1 + 4., line, MINT);
                self.hits.add(place, Hit::NewRule);
            }
            Rect { y0: rest.y0 + 35., ..rest }
        } else {
            rest
        };
        g.canvas.clip(crate::strip::scaled(list, g.scale));
        match self.side {
            Side::Styles => self.draw_styles(g, list),
            Side::Computed => self.draw_computed(g, list),
            Side::Layout => self.draw_boxes(g, list),
            Side::Listeners => self.draw_listeners(g, list),
        }
        g.canvas.unclip();
        g.scrollbar(list, &self.side_scroll);
    }

    fn draw_styles(&mut self, g: &mut Paint, area: Rect) {
        let filter = self.filter.text().trim().to_lowercase();
        let styles = std::mem::take(&mut self.styles);
        let mut y = area.y0 + 4. - self.side_scroll.offset;
        let start = y;
        let shows = |y: f64| y + ROW > area.y0 && y < area.y1;
        for style in &styles {
            let Some(id) = &style.id else {
                if filter.is_empty() {
                    if shows(y) {
                        g.block(area.x0, y, area.width(), ROW + 2., BAR);
                        let place = Rect::new(area.x0 + 10., y, area.x1 - 10., y + ROW + 2.);
                        g.cell(&style.selector, place, 12., MUTED);
                    }
                    y += ROW + 8.;
                }
                continue;
            };
            let fits = |property: &Property| {
                filter.is_empty()
                    || property.name.to_lowercase().contains(&filter)
                    || property.value.to_lowercase().contains(&filter)
            };
            let is_named = !filter.is_empty() && style.selector.to_lowercase().contains(&filter);
            let new = style.properties.len();
            let is_new = matches!(&self.edit, Some((Edit::Property { style, index, .. }, ..)) if style == id && *index >= new);
            if !filter.is_empty() && !is_named && !is_new && !style.properties.iter().any(&fits) {
                continue;
            }
            for around in &style.around {
                if shows(y) {
                    g.cell(around, Rect::new(area.x0 + 12., y, area.x1 - 12., y + ROW), 12., MUTED);
                }
                y += ROW;
            }
            if shows(y) {
                let is_edited =
                    matches!(&self.edit, Some((Edit::Selector(edited), ..)) if edited == id);
                let sheet = g.width(&style.sheet, SMALL).min(area.width() * 0.4);
                let place = Rect::new(area.x1 - 12. - sheet, y, area.x1 - 11., y + ROW);
                g.cell(&style.sheet, place, SMALL, MUTED);
                let line = Rect::new(area.x0 + 12., y, place.x0 - 24., y + ROW);
                if is_edited {
                    self.draw_edit(g, line.inset((4., 4.)));
                } else {
                    let end = g.cell(&style.selector, line, TEXT, INK);
                    g.label(" {", end, y + 14., TEXT, MUTED);
                    if style.selector != "element.style" || !style.sheet.is_empty() {
                        self.hits.add(Rect { x1: end, ..line }, Hit::Selector(id.clone()));
                    }
                }
            }
            y += ROW;
            for (index, property) in style.properties.iter().enumerate() {
                let is_edited = matches!(&self.edit, Some((Edit::Property { style, index: at, .. }, ..)) if style == id && *at == index);
                if !is_edited && (!fits(property) && !is_named || property.is_not_inherited) {
                    continue;
                }
                if shows(y) {
                    let place = Rect::new(area.x0, y, area.x1 - 10., y + ROW);
                    self.draw_property(g, id, index, property, place);
                }
                y += ROW;
            }
            if is_new {
                if shows(y) {
                    self.draw_edit(g, Rect::new(area.x0 + 30., y - 4., area.x1 - 12., y + ROW + 4.));
                }
                y += ROW;
            }
            if shows(y) {
                g.label("}", area.x0 + 12., y + 14., TEXT, MUTED);
                self.hits.add(Rect::new(area.x0, y, area.x1 - 10., y + ROW), Hit::Add(id.clone()));
                let place = Rect::new(area.x0 + 26., y, area.x1 - 10., y + ROW);
                if self.hover.is_some_and(|hover| Rect { x0: area.x0, ..place }.contains(hover)) {
                    g.cell("Add a property", place, SMALL, MUTED);
                }
            }
            y += ROW + 3.;
            if shows(y - 4.) {
                g.block(area.x0 + 10., y - 2., area.width() - 20., 1., RULE);
            }
            y += 3.;
        }
        if styles.is_empty() {
            let text = if self.chosen.is_some() { "No styles" } else { "Choose an element" };
            g.label(text, area.x0 + 14., area.y0 + 22., TEXT, MUTED);
        }
        self.styles = styles;
        self.side_scroll.fit(y - start + 10., area.height());
    }

    fn draw_property(&mut self, g: &mut Paint, id: &str, index: usize, property: &Property, place: Rect) {
        let hit = |make: fn(String, usize) -> Hit| make(id.to_owned(), index);
        let y = place.y0 + 14.;
        let is_hovered = self.hover.is_some_and(|hover| place.contains(hover));
        if is_hovered {
            g.fill(place, HOVER);
        }
        if is_hovered || property.is_disabled {
            g.checkbox(Point::new(place.x0 + 18., place.center().y), !property.is_disabled);
        }
        self.hits.add(
            Rect { x1: place.x0 + 28., ..place },
            hit(|style, index| Hit::Toggle { style, index }),
        );
        let is_off = property.is_disabled || property.is_overridden || property.is_unknown;
        let (name_color, value_color) = if is_off { (MUTED, MUTED) } else { (GOLD, BLUE) };
        let edited = match &self.edit {
            Some((Edit::Property { style, index: at, part }, ..)) if style == id && *at == index => {
                Some(part.clone())
            }
            _ => None,
        };
        let from = place.x0 + 30.;
        let mut x = if edited == Some(Part::Name) {
            let field = Rect::new(from - 4., place.y0 - 4., from + 190., place.y1 + 4.);
            self.draw_edit(g, field);
            field.x1 + 4.
        } else {
            let end = g.cell(&property.name, Rect { x0: from, ..place }, TEXT, name_color);
            self.hits.add(
                Rect::new(from, place.y0, end, place.y1),
                hit(|style, index| Hit::Name { style, index }),
            );
            g.label(":", end, y, TEXT, MUTED) + 7.
        };
        if edited == Some(Part::Value) {
            return self.draw_edit(g, Rect::new(x - 4., place.y0 - 4., place.x1, place.y1 + 4.));
        }
        if let Some(color) = color_in(&property.value) {
            g.fill(Rect::new(x, place.y0 + 4., x + 11., place.y0 + 15.), RULE);
            g.fill(Rect::new(x + 1., place.y0 + 5., x + 10., place.y0 + 14.), color);
            x += 16.;
        }
        let end = if property.is_unknown { place.x1 - 14. } else { place.x1 };
        let stop = g.cell(&value_of(property), Rect::new(x, place.y0, end, place.y1), TEXT, value_color);
        self.hits.add(
            Rect::new(x, place.y0, stop.max(x + 30.), place.y1),
            hit(|style, index| Hit::Value { style, index }),
        );
        if property.is_unknown {
            g.label("!", stop + 6., y, TEXT, RED);
        }
        if property.is_overridden || property.is_disabled {
            g.block(from, place.center().y, stop - from, 1., MUTED);
        }
    }

    fn draw_computed(&mut self, g: &mut Paint, area: Rect) {
        let filter = self.filter.text().trim().to_lowercase();
        let list: Vec<&(String, String)> = (self.computed.iter())
            .filter(|(name, value)| filter.is_empty() || name.contains(&filter) || value.to_lowercase().contains(&filter))
            .collect();
        self.side_scroll.fit(list.len() as f64 * ROW + 8., area.height());
        let middle = area.x0 + (area.width() * 0.45).min(230.);
        for index in self.side_scroll.rows(ROW, list.len()) {
            let (name, value) = list[index];
            let y = area.y0 + 4. + index as f64 * ROW - self.side_scroll.offset;
            let line = Rect::new(area.x0, y, area.x1 - 10., y + ROW);
            if self.hover.is_some_and(|hover| line.contains(hover)) {
                g.fill(line, HOVER);
            }
            g.cell(name, Rect::new(area.x0 + 12., y, middle - 8., y + ROW), TEXT, GOLD);
            let mut x = middle;
            if let Some(color) = color_in(value) {
                g.fill(Rect::new(x, y + 4., x + 11., y + 15.), RULE);
                g.fill(Rect::new(x + 1., y + 5., x + 10., y + 14.), color);
                x += 16.;
            }
            g.cell(value, Rect::new(x, y, area.x1 - 10., y + ROW), TEXT, BLUE);
            self.hits.add(line, Hit::Copy(format!("{name}: {value};")));
        }
    }

    fn draw_boxes(&mut self, g: &mut Paint, area: Rect) {
        self.side_scroll.fit(0., area.height());
        let Some(boxes) = &self.boxes else {
            g.label("Not displayed", area.x0 + 14., area.y0 + 22., TEXT, MUTED);
            return;
        };
        let round = |number: f64| ((number * 100.).round() / 100.).to_string();
        let [margin, border, padding, content] = boxes.sides;
        let names = ["margin", "border", "padding"];
        let colors = [
            Color::from_rgb8(84, 62, 38),
            Color::from_rgb8(94, 84, 42),
            Color::from_rgb8(48, 78, 52),
            Color::from_rgb8(42, 70, 98),
        ];
        let width = (area.width() - 32.).clamp(200., 380.);
        let mut place = Rect::new(area.x0 + 16., area.y0 + 14., area.x0 + 16. + width, area.y0 + 196.);
        for (index, (outer, inner)) in
            [(margin, border), (border, padding), (padding, content)].into_iter().enumerate()
        {
            g.fill(place, colors[index]);
            let gaps = [inner[0] - outer[0], inner[1] - outer[1], outer[2] - inner[2], outer[3] - inner[3]];
            g.label(names[index], place.x0 + 5., place.y0 + 14., SMALL, INK);
            let middle = place.center();
            let mut write = |number: f64, x: f64, y: f64| {
                let text = if number == 0. { "-".to_owned() } else { round(number) };
                let width = g.width(&text, SMALL);
                g.label(&text, x - width / 2., y, SMALL, INK);
            };
            write(gaps[0], place.x0 + 16., middle.y + 4.);
            write(gaps[1], middle.x, place.y0 + 14.);
            write(gaps[2], place.x1 - 16., middle.y + 4.);
            write(gaps[3], middle.x, place.y1 - 7.);
            place = place.inset((-32., -23.));
        }
        g.fill(place, colors[3]);
        let size = format!("{} × {}", round(content[2] - content[0]), round(content[3] - content[1]));
        let text = g.width(&size, 12.);
        g.label(&size, place.center().x - text / 2., place.center().y + 4., 12., INK);
        let y = area.y0 + 220.;
        let outer = format!("Border box  {} × {}", round(border[2] - border[0]), round(border[3] - border[1]));
        g.label(&outer, area.x0 + 16., y, TEXT, INK);
        let at = format!("In the window  {}, {}", round(border[0]), round(border[1]));
        g.label(&at, area.x0 + 16., y + ROW, TEXT, MUTED);
    }

    fn draw_listeners(&mut self, g: &mut Paint, area: Rect) {
        self.side_scroll.fit(self.listeners.len() as f64 * ROW + 8., area.height());
        if self.listeners.is_empty() {
            g.label("Nothing listens here", area.x0 + 14., area.y0 + 22., TEXT, MUTED);
        }
        let middle = area.x0 + area.width() * 0.45;
        for index in self.side_scroll.rows(ROW, self.listeners.len()) {
            let (kind, on, is_capture) = &self.listeners[index];
            let y = area.y0 + 4. + index as f64 * ROW - self.side_scroll.offset;
            g.cell(kind, Rect::new(area.x0 + 12., y, middle - 8., y + ROW), TEXT, GOLD);
            let on = if *is_capture { format!("{on}  (capture)") } else { on.clone() };
            g.cell(&on, Rect::new(middle, y, area.x1 - 10., y + ROW), TEXT, INK);
        }
    }

    // The keyboard

    fn move_choice(&mut self, by: isize, context: &Context) {
        let at = self.rows.iter().position(|row| Some(row.node) == self.chosen);
        let mut index = at.map_or(0, |at| at.saturating_add_signed(by)).min(self.rows.len().saturating_sub(1));
        // End tags belong to the same element.
        while by != 0 && self.rows.get(index).is_some_and(|row| row.is_end) {
            let next = index.saturating_add_signed(by.signum());
            if next == index || next >= self.rows.len() {
                return;
            }
            index = next;
        }
        if let Some(row) = self.rows.get(index) {
            self.choose(row.node, context);
        }
    }

    fn tree_key(&mut self, key: &Key, context: &Context) -> bool {
        let Some(id) = self.chosen else { return false };
        let Some(node) = self.tree.nodes.get(&id) else { return false };
        let (is_open, can_open) = (node.is_open, self.tree.can_open(node));
        let (kind, parent) = (node.kind, node.parent);
        let page = (self.tree_area.height() / ROW) as isize - 1;
        match key {
            Key::Named(NamedKey::ArrowUp) => self.move_choice(-1, context),
            Key::Named(NamedKey::ArrowDown) => self.move_choice(1, context),
            Key::Named(NamedKey::PageUp) => self.move_choice(-page.max(1), context),
            Key::Named(NamedKey::PageDown) => self.move_choice(page.max(1), context),
            Key::Named(NamedKey::ArrowRight) if can_open && !is_open => self.set_open(id, true, context),
            Key::Named(NamedKey::ArrowRight) => self.move_choice(1, context),
            Key::Named(NamedKey::ArrowLeft) if can_open && is_open => self.set_open(id, false, context),
            Key::Named(NamedKey::ArrowLeft) => {
                if self.rows.iter().any(|row| row.node == parent) {
                    self.choose(parent, context);
                }
            }
            Key::Named(NamedKey::Enter) if kind == ELEMENT => self.start(Edit::Attribute(id, None), ""),
            Key::Named(NamedKey::Enter) if kind == TEXT_NODE => self.edit_text(id),
            Key::Named(NamedKey::Delete | NamedKey::Backspace) => {
                self.move_choice(-1, context);
                self.ask(context, "DOM.removeNode", json!({ "nodeId": id }), Reply::Changed);
            }
            Key::Character(key) if keys::has_command(context.modifiers) => {
                match key.to_lowercase().as_str() {
                    "c" => self.copy(true, context),
                    "f" => self.focus = Focus::Search,
                    _ => return false,
                }
            }
            _ => return false,
        }
        self.is_changed = true;
        true
    }

    fn edit_text(&mut self, id: u64) {
        let Some(value) = self.tree.nodes.get(&id).map(|node| node.value.clone()) else { return };
        if value.contains('\n') || value.ends_with('…') {
            self.message = Some("Text with several lines can't be changed here".into());
            self.is_changed = true;
        } else {
            self.start(Edit::Text(id), &value);
        }
    }

    fn copy(&mut self, is_html: bool, context: &Context) {
        if let Some(id) = self.chosen {
            let method = if is_html { "DOM.getOuterHTML" } else { "DOM.getSelector" };
            self.ask(context, method, json!({ "nodeId": id }), Reply::Copy);
        }
    }
}

fn value_of(property: &Property) -> String {
    let important = if property.is_important { " !important" } else { "" };
    format!("{}{important}", property.value)
}

fn set_value(property: &mut Property, text: &str) {
    let text = text.trim().trim_end_matches(';').trim();
    let start = text.rfind('!').filter(|at| text[at + 1..].trim().eq_ignore_ascii_case("important"));
    property.is_important = start.is_some();
    property.value = text[..start.unwrap_or(text.len())].trim().to_owned();
    property.is_cut = false;
}

impl Tool for Elements {
    fn draw(&mut self, g: &mut Paint, area: Rect) {
        self.is_changed = false;
        self.hits.clear();
        g.fill(area, BG);
        let (bar, rest) = toolbar(g, area);
        let pick = button(g, "Pick", bar.x0 + 4., bar, if self.is_picking { MINT } else { INK });
        self.hits.add(pick, Hit::Pick);
        let is_wide = bar.width() > 440.;
        let mut end = bar.x1 - 6.;
        if is_wide {
            for (text, hit) in [("Copy selector", Hit::CopySelector), ("Copy HTML", Hit::CopyHtml)] {
                let width = g.width(text, 12.) + 16.;
                let place = button(g, text, end - width, bar, MUTED);
                self.hits.add(place, hit);
                end = place.x0;
            }
        }
        let count = self.found.as_ref().map(|(_, _, count, index)| match count {
            0 => "None".to_owned(),
            _ => format!("{} of {count}", index + 1),
        });
        if let Some(count) = &count {
            let width = g.width(count, SMALL);
            g.label(count, end - width - 6., bar.y0 + 19., SMALL, MUTED);
            end -= width + 12.;
        }
        let place = Rect::new(pick.x1 + 4., bar.y0 + 1.5, end - 4., bar.y0 + 28.5);
        if place.width() > 40. {
            if self.focus == Focus::Search
                && let Some(x) = self.pressed_at.take()
            {
                let position = Paint::position(g.fonts, &self.search, place, g.scale, x);
                self.search.move_to(position, false);
            }
            g.field(&self.search, place, "Find by text or selector", self.focus == Focus::Search);
            self.hits.add(place, Hit::Search);
        }
        let (tree, side) = self.split.place(g, rest);
        self.draw_tree(g, tree);
        self.draw_side(g, side);
        self.pressed_at = None;
    }

    fn is_dirty(&self) -> bool {
        self.is_changed || !self.inbox.borrow().is_empty()
    }

    fn page_changed(&mut self, context: &Context) {
        self.is_shown = true;
        self.inbox.take();
        self.awaited.clear();
        self.load(context);
    }

    fn shown(&mut self, context: &Context) {
        self.is_shown = true;
        self.is_changed = true;
        if self.tree.root.is_none() {
            self.load(context);
        } else {
            self.load_side(context);
        }
    }

    fn hidden(&mut self, context: &Context) {
        self.is_shown = false;
        self.is_picking = false;
        self.highlight(None, context);
    }

    fn update(&mut self, context: &Context) {
        self.hear(context);
        if self.is_stale && self.is_shown && self.edit.is_none() {
            self.load_side(context);
        }
    }

    fn event(&mut self, event: &Event, context: &Context) {
        let params = &event.params;
        let id = params["nodeId"].as_u64().unwrap_or_default();
        match event.method.as_str() {
            "DOM.documentUpdated" => {
                if self.is_shown {
                    self.load(context);
                } else {
                    self.tree = Tree::default();
                    self.rows.clear();
                    self.chosen = None;
                }
                return;
            }
            "DOM.setChildNodes" => {
                let parent = params["parentId"].as_u64().unwrap_or_default();
                self.tree.set_children(parent, &params["nodes"]);
                self.rows = self.tree.rows();
                if self.chosen.is_some_and(|id| !self.tree.nodes.contains_key(&id)) {
                    self.chosen = None;
                    self.clear_side();
                    if self.tree.nodes.contains_key(&parent) {
                        self.choose(parent, context);
                    }
                }
            }
            "DOM.childNodeCountUpdated" => {
                if let Some(node) = self.tree.nodes.get_mut(&id) {
                    node.count = params["childNodeCount"].as_u64().unwrap_or_default() as usize;
                    // It had none, and the user opens it as soon as it has some.
                    if node.is_open {
                        node.children = None;
                        self.fetch(id, context);
                    }
                }
                self.rows = self.tree.rows();
            }
            "DOM.attributeModified" | "DOM.attributeRemoved" => {
                let Some(node) = self.tree.nodes.get_mut(&id) else { return };
                let name = params["name"].as_str().unwrap_or_default();
                match params["value"].as_str() {
                    None => node.attributes.retain(|(known, _)| known != name),
                    Some(value) => match node.attributes.iter_mut().find(|(known, _)| known == name) {
                        Some((_, known)) => *known = value.to_owned(),
                        None => node.attributes.push((name.to_owned(), value.to_owned())),
                    },
                }
                // Classes and styles of those around count as well.
                self.is_stale = true;
            }
            "DOM.characterDataModified" => {
                let Some(node) = self.tree.nodes.get_mut(&id) else { return };
                node.value = text_of(&params["characterData"]);
                self.rows = self.tree.rows();
            }
            "Page.frameNavigated" | "Page.frameDetached" => {
                let frame = params["frame"]["id"].as_str().or(params["frameId"].as_str());
                let holder = self.tree.nodes.iter().find(|(_, node)| frame.is_some() && node.frame.as_deref() == frame);
                let Some(id) = holder.map(|(id, _)| *id) else { return };
                let inside = self.tree.nodes.get_mut(&id).and_then(|node| node.children.take());
                inside.into_iter().flatten().for_each(|child| self.tree.remove(child));
                if event.method == "Page.frameNavigated" && self.tree.nodes[&id].is_open {
                    self.fetch(id, context);
                }
                self.rows = self.tree.rows();
            }
            _ => return,
        }
        self.is_changed = true;
    }

    fn press(&mut self, at: Point, context: &Context) {
        self.is_changed = true;
        self.message = None;
        if self.split.press(at) {
            return;
        }
        let hit = self.hits.at(at);
        if hit == Some(Hit::Field) {
            self.focus = Focus::Edit;
            self.pressed_at = Some(at.x);
            return;
        }
        // Pressing elsewhere keeps what was typed.
        self.finish(false, context);
        self.focus = Focus::Tree;
        let is_double = context.clicks == 2;
        match hit {
            Some(Hit::Pick) => self.wants_pick = true,
            Some(Hit::Search) => {
                self.focus = Focus::Search;
                self.pressed_at = Some(at.x);
            }
            Some(Hit::Filter) => {
                self.focus = Focus::Filter;
                self.pressed_at = Some(at.x);
            }
            Some(Hit::CopyHtml) => self.copy(true, context),
            Some(Hit::CopySelector) => self.copy(false, context),
            Some(Hit::Arrow(id)) => {
                let is_open = self.tree.nodes.get(&id).is_some_and(|node| node.is_open);
                self.set_open(id, !is_open, context);
            }
            Some(Hit::Row(row)) => {
                if is_double && let Some(node) = self.tree.nodes.get(&row.node) {
                    let is_open = node.is_open;
                    self.set_open(row.node, !is_open, context);
                }
                self.choose_quietly(row.node, context);
            }
            Some(Hit::Attribute(id, name)) if is_double => {
                let node = self.tree.nodes.get(&id);
                let value = node.and_then(|node| node.attributes.iter().find(|(known, _)| *known == name));
                match value {
                    Some((_, value)) if value.ends_with('…') || value.contains('\n') => {
                        self.message = Some("This value is too long to be changed here".into());
                    }
                    Some((_, value)) => {
                        let text = format!("{name}=\"{}\"", value.replace('&', "&amp;").replace('"', "&quot;"));
                        self.start(Edit::Attribute(id, Some(name)), &text);
                    }
                    None => {}
                }
            }
            Some(Hit::Attribute(id, _)) => self.choose_quietly(id, context),
            Some(Hit::TextOf(id)) if is_double => self.edit_text(id),
            Some(Hit::TextOf(id)) => {
                let is_row = self.rows.iter().any(|row| row.node == id);
                let parent = self.tree.nodes.get(&id).map_or(id, |node| node.parent);
                self.choose_quietly(if is_row { id } else { parent }, context);
            }
            Some(Hit::Side(side)) => {
                self.side = side;
                self.side_scroll = Scroll::default();
                self.load_side(context);
            }
            Some(Hit::NewRule) => {
                let node = self.chosen.and_then(|id| Some((id, self.tree.nodes.get(&id)?)));
                if let Some((id, node)) = node.filter(|(_, node)| node.kind == ELEMENT) {
                    let params = json!({ "nodeId": id, "selector": selector_for(node) });
                    self.ask(context, "CSS.addRuleForNode", params, Reply::Rule(id));
                }
            }
            Some(Hit::Toggle { style, index }) => {
                if let Some(changed) = self.style_mut(&style)
                    && let Some(property) = changed.properties.get_mut(index)
                {
                    property.is_disabled = !property.is_disabled;
                    let properties = changed.properties.clone();
                    self.write_style(&style, &properties, context);
                }
            }
            Some(Hit::Name { style, index }) => {
                let property = self.style(&style).and_then(|style| style.properties.get(index));
                if let Some(name) = property.map(|property| property.name.clone()) {
                    self.start(Edit::Property { style, index, part: Part::Name }, &name);
                }
            }
            Some(Hit::Value { style, index }) => {
                let property = self.style(&style).and_then(|style| style.properties.get(index)).cloned();
                match property {
                    Some(property) if property.is_cut || property.value.contains('\n') => {
                        self.message = Some("This value is too long to be changed here".into());
                    }
                    Some(property) => {
                        let edit = Edit::Property { style, index, part: Part::Value };
                        self.start(edit, &value_of(&property));
                    }
                    None => {}
                }
            }
            Some(Hit::Add(style)) => {
                if let Some(index) = self.style(&style).map(|style| style.properties.len()) {
                    self.start(Edit::Property { style, index, part: Part::Name }, "");
                }
            }
            Some(Hit::Selector(style)) => {
                if let Some(text) = self.style(&style).map(|style| style.selector.clone()) {
                    self.start(Edit::Selector(style), &text);
                }
            }
            Some(Hit::Copy(text)) => {
                context.copy(&text);
                self.message = Some("Copied".into());
            }
            Some(Hit::Field) | None => {}
        }
    }

    fn point(&mut self, at: Option<Point>, context: &Context) {
        if let Some(at) = at
            && self.split.drag(at)
        {
            self.is_changed = true;
            return;
        }
        let row = |at: Option<Point>| at.map(|at| ((at.y / ROW * 4.) as i64, at.x > self.side_area.x0));
        if row(at) != row(self.hover) {
            self.is_changed = true;
        }
        self.hover = at;
        let node = at.filter(|at| self.tree_area.contains(*at)).and_then(|at| {
            let index = ((at.y - self.tree_area.y0 - 4. + self.scroll.offset) / ROW) as usize;
            let row = self.rows.get(index)?;
            let node = self.tree.nodes.get(&row.node)?;
            matches!(node.kind, ELEMENT | TEXT_NODE).then_some(row.node)
        });
        self.highlight(node, context);
    }

    fn release(&mut self, _: &Context) {
        self.split.release();
    }

    fn scroll(&mut self, at: Point, (_, y): (f64, f64), _: &Context) {
        let scroll = if self.tree_area.contains(at) { &mut self.scroll } else { &mut self.side_scroll };
        self.is_changed |= scroll.by(y);
    }

    fn key(&mut self, event: &KeyEvent, context: &Context) -> bool {
        self.is_changed = true;
        self.message = None;
        match self.focus {
            Focus::Tree => return self.tree_key(&event.logical_key, context),
            Focus::Search => match type_into(&mut self.search, event, context.modifiers) {
                Typed::Done => self.find(context.modifiers.shift_key(), context),
                Typed::Cancelled if self.found.is_none() && self.search.text().is_empty() => return false,
                Typed::Cancelled => {
                    self.found = None;
                    self.search.set("");
                }
                Typed::Tab => self.focus = Focus::Tree,
                Typed::Changed | Typed::Moved => {}
            },
            Focus::Filter => match type_into(&mut self.filter, event, context.modifiers) {
                Typed::Cancelled if self.filter.text().is_empty() => return false,
                Typed::Cancelled => self.filter.set(""),
                Typed::Tab | Typed::Done => self.focus = Focus::Tree,
                Typed::Changed => self.side_scroll = Scroll::default(),
                Typed::Moved => {}
            },
            Focus::Edit => {
                let Some((edit, field, _)) = &mut self.edit else {
                    self.focus = Focus::Tree;
                    return false;
                };
                let is_value = matches!(edit, Edit::Property { part: Part::Value, .. });
                let step = match event.logical_key {
                    Key::Named(NamedKey::ArrowUp) => 1.,
                    Key::Named(NamedKey::ArrowDown) => -1.,
                    _ => 0.,
                };
                if is_value && step != 0. {
                    let modifiers = context.modifiers;
                    let size = if modifiers.shift_key() { 10. } else if modifiers.alt_key() { 0.1 } else { 1. };
                    if let Some((text, cursor)) = turn_number(field.text(), field.cursor(), step * size) {
                        field.set(&text);
                        field.move_to(cursor, false);
                        self.preview(context);
                    }
                    return true;
                }
                match type_into(field, event, context.modifiers) {
                    Typed::Done => self.finish(is_value || matches!(self.edit, Some((Edit::Property { .. }, ..))), context),
                    Typed::Tab => self.finish(true, context),
                    Typed::Cancelled => self.cancel(context),
                    Typed::Changed => self.preview(context),
                    Typed::Moved => {}
                }
            }
        }
        true
    }

    fn wants_key(&self, event: &KeyEvent, modifiers: winit::keyboard::ModifiersState) -> bool {
        super::ui::is_find(event, modifiers)
    }

    fn insert(&mut self, text: &str, context: &Context) {
        self.is_changed = true;
        match self.focus {
            Focus::Tree => {}
            Focus::Search => self.search.insert(text),
            Focus::Filter => self.filter.insert(text),
            Focus::Edit => {
                if let Some((_, field, _)) = &mut self.edit {
                    field.insert(text);
                    self.preview(context);
                }
            }
        }
    }

    fn blur(&mut self, context: &Context) {
        self.finish(false, context);
        self.highlight(None, context);
        self.is_changed = true;
    }

    fn choose_node(&mut self, nodes: Vec<u64>, context: &Context) {
        self.is_picking = false;
        self.is_changed = true;
        self.awaited = nodes.into();
        if self.tree.root.is_some() {
            self.reveal_next(context);
        }
    }

    fn highlight(&mut self, node: Option<u64>, context: &Context) {
        if self.highlighted == node {
            return;
        }
        // The frames of other documents each have their own.
        if let Some(last) = self.highlighted.take()
            && node.is_none_or(|node| node >> 32 != last >> 32)
        {
            self.ask(context, "Overlay.hideHighlight", json!({ "nodeId": last }), Reply::Children(0));
        }
        self.highlighted = node;
        if let Some(node) = node {
            self.ask(context, "Overlay.highlightNode", json!({ "nodeId": node }), Reply::Children(0));
        }
    }

    fn takes_pick(&mut self) -> bool {
        std::mem::take(&mut self.wants_pick)
    }

    fn set_picking(&mut self, is_picking: bool) {
        self.is_picking = is_picking;
        self.is_changed = true;
    }

    fn status(&self) -> Option<String> {
        if self.is_picking {
            return Some("Click an element on the page. Esc cancels".into());
        }
        self.message.clone()
    }
}

impl Elements {
    /// Chooses what the user has pressed, which is in view.
    fn choose_quietly(&mut self, id: u64, context: &Context) {
        if self.chosen != Some(id) {
            self.choose(id, context);
            self.shows_chosen = false;
        }
    }
}

/// What a new rule for an element is for.
fn selector_for(node: &Node) -> String {
    let value = |name: &str| node.attributes.iter().find(|(known, _)| known == name).map(|(_, value)| value.as_str());
    let is_plain = |name: &&str| {
        name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    };
    if let Some(id) = value("id").filter(is_plain) {
        return format!("#{id}");
    }
    let classes: Vec<&str> =
        value("class").into_iter().flat_map(str::split_whitespace).filter(is_plain).take(3).collect();
    if classes.is_empty() { node.name.clone() } else { format!(".{}", classes.join(".")) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn element(id: u64, name: &str, children: Value) -> Value {
        json!({ "nodeId": id, "nodeType": 1, "nodeName": name.to_uppercase(), "localName": name,
            "attributes": ["class", "a b"], "childNodeCount": children.as_array().map_or(0, Vec::len),
            "children": children })
    }

    fn text(id: u64, value: &str) -> Value {
        json!({ "nodeId": id, "nodeType": 3, "nodeName": "#text", "localName": "", "nodeValue": value })
    }

    fn tree() -> Tree {
        let mut tree = Tree::default();
        let list = element(3, "ul", json!([element(4, "li", json!([text(5, "one")])), element(6, "li", json!([]))]));
        let root = json!({ "nodeId": 1, "nodeType": 9, "nodeName": "#document",
            "childNodeCount": 1, "children": [element(2, "body", json!([list]))] });
        tree.root = tree.add(&root, 0);
        tree
    }

    #[test]
    fn the_tree_shows_what_is_open() {
        let mut tree = tree();
        assert_eq!(tree.rows().len(), 1);
        for id in [2, 3] {
            tree.nodes.get_mut(&id).unwrap().is_open = true;
        }
        let rows: Vec<_> = tree.rows().iter().map(|row| (row.node, row.depth, row.is_end)).collect();
        // The text of the first item is in its own line.
        let expected = [(2, 0, false), (3, 1, false), (4, 2, false), (6, 2, false), (3, 1, true), (2, 0, true)];
        assert_eq!(rows, expected);
    }

    #[test]
    fn only_the_element_around_a_frame_holds_it() {
        let mut tree = Tree::default();
        let mut inside = element(3, "html", json!([]));
        let mut around = element(2, "iframe", json!([]));
        inside["frameId"] = "one".into();
        around["frameId"] = "one".into();
        tree.add(&around, 0);
        tree.add(&inside, 2);
        assert_eq!(tree.nodes[&2].frame.as_deref(), Some("one"));
        assert_eq!(tree.nodes[&3].frame, None);
    }

    #[test]
    fn nodes_that_go_are_forgotten_and_others_stay_open() {
        let mut tree = tree();
        tree.nodes.get_mut(&3).unwrap().is_open = true;
        tree.set_children(3, &json!([
            { "nodeId": 6, "nodeType": 1, "nodeName": "LI", "localName": "li" },
            { "nodeId": 7, "nodeType": 1, "nodeName": "LI", "localName": "li" },
        ]));
        assert!(!tree.nodes.contains_key(&4) && !tree.nodes.contains_key(&5));
        assert_eq!(tree.nodes[&3].children, Some(vec![6, 7]));
        assert!(tree.nodes[&3].is_open);
        // What the page says of nodes that nobody knows changes nothing.
        tree.set_children(99, &json!([{ "nodeId": 100 }]));
        assert!(!tree.nodes.contains_key(&100));
    }

    #[test]
    fn styles_that_are_off_are_comments() {
        let mut property = Property { name: "color".into(), ..Property::default() };
        set_value(&mut property, " red ! IMPORTANT; ");
        assert_eq!((property.value.as_str(), property.is_important), ("red", true));
        let off = Property { is_disabled: true, ..property.clone() };
        assert_eq!(css_text(&[property, off]), "color: red !important; /* color: red !important; */ ");
    }

    #[test]
    fn arrows_change_the_number_at_the_cursor() {
        assert_eq!(turn_number("1px 12px", 5, 1.), Some(("1px 13px".into(), 6)));
        assert_eq!(turn_number("1px 12px", 8, -10.), Some(("1px 2px".into(), 5)));
        assert_eq!(turn_number("-1px", 2, 1.), Some(("0px".into(), 1)));
        assert_eq!(turn_number("0.5", 3, 0.1), Some(("0.6".into(), 3)));
        assert_eq!(turn_number("#112233", 7, 1.), None);
        assert_eq!(turn_number("red", 3, 1.), None);
    }

    #[test]
    fn colours_have_a_square() {
        assert!(color_in("rgb(10, 20, 30)").is_some());
        assert!(color_in("#abc").is_some());
        assert!(color_in("1px solid red").is_none());
        assert!(color_in("auto").is_none());
    }
}
