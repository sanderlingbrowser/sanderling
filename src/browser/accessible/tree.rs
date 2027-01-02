//! One tree of the window for the system: the browser's own buttons and lists, and the page with its
//! frames. AccessKit ends the program if a tree is not sound, so everything that comes from pages is
//! put together anew here, with numbers of our own and without anything that points elsewhere.

use std::collections::{HashMap, HashSet};

use servo::WebViewId;
use servo::accesskit::{
    Action, ActionData, ActionRequest, Affine, Live, Node, NodeId, Rect, Role, TextPosition,
    TextSelection, TreeId, TreeInfo as About, TreeUpdate,
};

use super::pages::{MOST_NODES, Page};
use super::text;
use crate::browser::interface_tree::{Item, Key};

const WINDOW: NodeId = NodeId(0);
/// What is deeper hangs on the last one before.
const DEEPEST: usize = 200;

/// What a number stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Origin {
    Interface(Key),
    Page(WebViewId, TreeId, NodeId),
    /// A piece of the text of a node, by its place in it.
    Run(WebViewId, TreeId, NodeId, usize),
}

/// What an assistive program wants done.
#[derive(Debug)]
pub enum Wish {
    Interface(Key, ActionRequest),
    Page(ActionRequest),
}

/// Where a page is on the window, and what it is called.
pub struct Place {
    pub webview: WebViewId,
    pub top: TreeId,
    /// In pixels of the screen.
    pub corner: (f64, f64),
    pub title: String,
    /// From the browser and not from the page, which could name another site. With the document it
    /// is of, as the page before can still be there.
    pub address: Option<(TreeId, String)>,
}

#[derive(Default)]
pub struct Trees {
    numbers: HashMap<Origin, NodeId>,
    origins: HashMap<NodeId, Origin>,
    last: u64,
    /// What the system knows.
    sent: HashMap<NodeId, Node>,
    /// The same for each page, to leave it as it is while nothing changes there.
    pages: HashMap<WebViewId, Built>,
}

#[derive(Default)]
struct Built {
    root: Option<NodeId>,
    focus: Option<NodeId>,
    ids: Vec<NodeId>,
    corner: (f64, f64),
    title: String,
    address: Option<(TreeId, String)>,
}

/// The nodes that are new or have changed.
#[derive(Default)]
struct News {
    nodes: Vec<(NodeId, Node)>,
    seen: HashSet<NodeId>,
}

impl Trees {
    /// The system starts from nothing.
    pub fn send_all(&mut self) {
        self.sent.clear();
        self.pages.clear();
    }

    fn number(&mut self, origin: Origin) -> NodeId {
        *self.numbers.entry(origin).or_insert_with(|| {
            self.last += 1;
            let id = NodeId(self.last);
            self.origins.insert(id, origin);
            id
        })
    }

    fn add(&mut self, news: &mut News, id: NodeId, node: Node) {
        news.seen.insert(id);
        if self.sent.get(&id) != Some(&node) {
            self.sent.insert(id, node.clone());
            news.nodes.push((id, node));
        }
    }

    /// What is different from the last time. `focus` is None if the keys go to the page in front,
    /// which is the last one.
    pub fn update(
        &mut self,
        name: &str,
        items: Vec<Item>,
        focus: Option<Key>,
        pages: &mut [(Place, &mut Page)],
    ) -> TreeUpdate {
        let mut news = News::default();
        let mut children = Vec::new();
        for item in items {
            children.extend(self.add_item(&mut news, item));
        }
        let mut page_focus = None;
        for (place, page) in &mut *pages {
            let is_same = self.pages.get(&place.webview).is_some_and(|built| {
                !page.is_changed
                    && built.corner == place.corner
                    && built.title == place.title
                    && built.address == place.address
            });
            if !is_same {
                let built = self.build(&mut news, place, page);
                self.pages.insert(place.webview, built);
                page.is_changed = false;
            }
            let built = &self.pages[&place.webview];
            news.seen.extend(built.ids.iter().copied());
            children.extend(built.root);
            page_focus = built.focus.or(page_focus);
        }
        self.pages
            .retain(|id, _| pages.iter().any(|(place, _)| place.webview == *id));

        let mut window = Node::new(Role::Window);
        window.set_label(name);
        window.set_children(children);
        self.add(&mut news, WINDOW, window);

        let own = focus
            .and_then(|key| self.numbers.get(&Origin::Interface(key)))
            .copied();
        let focus = match focus {
            Some(_) => own,
            None => page_focus,
        };
        let seen = news.seen;
        self.sent.retain(|id, _| seen.contains(id));
        self.origins.retain(|id, _| seen.contains(id));
        self.numbers.retain(|_, id| seen.contains(id));
        TreeUpdate {
            nodes: news.nodes,
            tree: Some(About::new(WINDOW)),
            tree_id: TreeId::ROOT,
            focus: focus.filter(|focus| seen.contains(focus)).unwrap_or(WINDOW),
        }
    }

    /// None if it is there already.
    fn add_item(&mut self, news: &mut News, item: Item) -> Option<NodeId> {
        let Item {
            key,
            mut node,
            children,
        } = item;
        let id = self.number(Origin::Interface(key));
        if !news.seen.insert(id) {
            return None;
        }
        let children: Vec<_> = children
            .into_iter()
            .filter_map(|child| self.add_item(news, child))
            .collect();
        if let (Some(selection), Some(letters)) = (node.text_selection().copied(), children.first())
        {
            node.set_text_selection(TextSelection {
                anchor: TextPosition {
                    node: *letters,
                    ..selection.anchor
                },
                focus: TextPosition {
                    node: *letters,
                    ..selection.focus
                },
            });
        }
        node.set_children(children);
        self.add(news, id, node);
        Some(id)
    }

    fn build(&mut self, news: &mut News, place: &Place, page: &mut Page) -> Built {
        let mut walk = Walk {
            webview: place.webview,
            title: &place.title,
            address: place.address.as_ref(),
            top: place.top,
            seen: HashMap::new(),
            count: 0,
            documents: HashMap::new(),
            ids: Vec::new(),
            last: None,
            has_words: false,
        };
        let shift = Affine::translate(place.corner);
        let roots = walk.go(self, news, page, shift);
        let focus = walk.focus(self, page);
        page.tidy(place.top, &walk.seen);
        Built {
            root: roots,
            focus,
            ids: walk.ids,
            corner: place.corner,
            title: place.title.clone(),
            address: place.address.clone(),
        }
    }

    /// What to do about something that the system asks for. None if it is about what is gone.
    pub fn wish(&self, mut request: ActionRequest) -> Option<Wish> {
        let number = request.target_node;
        let origin = *self.origins.get(&number)?;
        if let Some(ActionData::SetTextSelection(selection)) = &mut request.data {
            for end in [&mut selection.anchor, &mut selection.focus] {
                // Pages and text boxes count from the start of the whole text.
                if let Some(Origin::Run(.., start)) = self.origins.get(&end.node) {
                    let piece = self
                        .sent
                        .get(&end.node)
                        .and_then(Node::value)
                        .unwrap_or_default();
                    end.character_index =
                        start + text::characters_before(piece, end.character_index);
                }
                end.node = NodeId(0);
            }
        }
        match origin {
            Origin::Interface(key) => Some(Wish::Interface(key, request)),
            Origin::Page(_, tree, node) | Origin::Run(_, tree, node, _) => {
                request.target_tree = tree;
                request.target_node = node;
                Some(Wish::Page(request))
            }
        }
    }

    /// As text, for people to look at.
    pub fn describe(&self, webview: WebViewId) -> Option<String> {
        let built = self.pages.get(&webview)?;
        let mut lines = String::new();
        let mut waiting = vec![(built.root?, 0)];
        while let Some((id, depth)) = waiting.pop() {
            let Some(node) = self.sent.get(&id) else {
                continue;
            };
            if node.role() == Role::TextRun {
                continue;
            }
            let has_focus = built.focus == Some(id);
            // What only holds others together is of no interest.
            let says_nothing =
                node.role() == Role::GenericContainer && node.label().is_none() && !has_focus;
            let mut next = depth;
            if !says_nothing {
                for _ in 0..depth {
                    lines.push_str(STEP);
                }
                super::describe::add(node, has_focus, &mut lines);
                lines.push('\n');
                next += 1;
            }
            waiting.extend(node.children().iter().rev().map(|child| (*child, next)));
        }
        Some(lines)
    }
}

/// Ordinary spaces at the start of a line are not drawn there.
const STEP: &str = "\u{a0}\u{a0}";

/// Goes through a page and all its frames once.
struct Walk<'a> {
    webview: WebViewId,
    title: &'a str,
    address: Option<&'a (TreeId, String)>,
    top: TreeId,
    seen: HashMap<TreeId, HashSet<NodeId>>,
    count: usize,
    /// The part of each document that stands for all of it.
    documents: HashMap<TreeId, NodeId>,
    ids: Vec<NodeId>,
    /// The last piece of text, for as long as it can still turn out to end its line.
    last: Option<(NodeId, Node)>,
    /// Whether there is anything to read on the line so far.
    has_words: bool,
}

/// A node whose children are still to come.
struct Open {
    /// None if its children go to the one above, as it says nothing itself.
    node: Option<(NodeId, Node)>,
    children: Vec<NodeId>,
    /// Those still to come, the last one first.
    waiting: Vec<Next>,
    /// Whether what comes after it is on another line.
    ends_line: bool,
}

struct Next {
    tree: TreeId,
    id: NodeId,
    shift: Option<Affine>,
    /// Where what is around it is, for text, which has no place of its own.
    around: Option<Rect>,
}

impl Walk<'_> {
    fn go(
        &mut self,
        trees: &mut Trees,
        news: &mut News,
        page: &Page,
        shift: Affine,
    ) -> Option<NodeId> {
        let root = page.trees.get(&self.top)?.root?;
        let mut open = vec![Open {
            node: None,
            children: Vec::new(),
            waiting: vec![Next {
                tree: self.top,
                id: root,
                shift: Some(shift),
                around: None,
            }],
            ends_line: true,
        }];
        let mut depth = 0;
        loop {
            let last = open.last_mut()?;
            if let Some(next) = last.waiting.pop() {
                if let Some(next) = self.open(trees, news, page, next, depth) {
                    depth += usize::from(next.node.is_some());
                    open.push(next);
                }
                continue;
            }
            let done = open.pop()?;
            if done.ends_line {
                self.end_line(trees, news);
            }
            let children = match done.node {
                Some((id, mut node)) => {
                    depth -= 1;
                    node.set_children(done.children);
                    self.ids.push(id);
                    trees.add(news, id, node);
                    vec![id]
                }
                None => done.children,
            };
            match open.last_mut() {
                Some(above) => above.children.extend(children),
                // The outermost always says something, by its shift.
                None => return children.into_iter().next(),
            }
        }
    }

    fn open(
        &mut self,
        trees: &mut Trees,
        news: &mut News,
        page: &Page,
        next: Next,
        depth: usize,
    ) -> Option<Open> {
        let Next {
            tree: tree_id,
            id,
            shift,
            around,
        } = next;
        let tree = page.trees.get(&tree_id)?;
        let from = tree.nodes.get(&id)?;
        self.count += 1;
        if self.count > MOST_NODES || !self.seen.entry(tree_id).or_default().insert(id) {
            return None;
        }
        if from.is_hidden() {
            // Its frames may show later, and do not say again what is in them.
            return None;
        }
        let origin = Origin::Page(self.webview, tree_id, id);
        if from.role() == Role::TextRun {
            let words = from.value().filter(|words| !words.is_empty())?;
            let runs = self.add_runs(trees, news, (tree_id, id), words, around, false);
            if words.trim().is_empty() {
                // Only for reading on over it.
                return Some(Open {
                    node: None,
                    children: runs,
                    waiting: Vec::new(),
                    ends_line: false,
                });
            }
            let mut node = Node::new(Role::Label);
            node.set_value(words);
            if let Some(around) = around {
                node.set_bounds(around);
            }
            return Some(Open {
                node: Some((trees.number(origin), node)),
                children: runs,
                waiting: Vec::new(),
                ends_line: false,
            });
        }
        let mut node = sound(from);
        let around = node.bounds().or(around.filter(|_| shift.is_none()));
        if let Some(shift) = shift {
            let own = node.transform().copied().unwrap_or(Affine::IDENTITY);
            node.set_transform(shift * own);
            node.set_role(Role::GenericContainer);
        }
        let mut children = Vec::new();
        let mut waiting: Vec<_> = Vec::new();
        let tag = from.html_tag().unwrap_or_default();
        let is_box = matches!(tag, "input" | "textarea");
        let ends_line = from.is_line_breaking_object() || shift.is_some() || tag == "br";
        if ends_line {
            self.end_line(trees, news);
        }
        let frame = from
            .tree_id()
            .filter(|frame| !self.seen.contains_key(frame));
        if let Some(frame) = frame {
            let corner = (from.bounds()).map_or((0.0, 0.0), |bounds| (bounds.x0, bounds.y0));
            if let Some(root) = page.trees.get(&frame).and_then(|tree| tree.root) {
                let shift = Affine::translate(finite(corner));
                waiting.push(Next {
                    tree: frame,
                    id: root,
                    shift: Some(shift),
                    around: None,
                });
            }
        } else if is_box && is_field(from.role()) {
            // What the browser itself has put in there says the same again.
            let words = from.value().unwrap_or_default();
            children = self.add_runs(trees, news, (tree_id, id), words, around, true);
            if let Some(selection) = from.text_selection() {
                let runs = text::runs(words);
                let position = |end: &TextPosition| {
                    let (run, character_index) = text::position(&runs, end.character_index);
                    TextPosition {
                        node: children[run],
                        character_index,
                    }
                };
                node.set_text_selection(TextSelection {
                    anchor: position(&selection.anchor),
                    focus: position(&selection.focus),
                });
            }
        } else if !is_box && !(tag == "select" && from.role() == Role::ComboBox) {
            waiting = from
                .children()
                .iter()
                .rev()
                .map(|child| Next {
                    tree: tree_id,
                    id: *child,
                    shift: None,
                    around,
                })
                .collect();
        }
        if matches!(
            from.role(),
            Role::RootWebArea | Role::Document | Role::PdfRoot
        ) {
            // Programs that fill in passwords go by it.
            node.clear_url();
        }
        if node.role() == Role::RootWebArea {
            if node.label().is_none() && self.documents.is_empty() {
                node.set_label(self.title);
            }
            if let Some((document, address)) = self.address
                && *document == tree_id
                && !self.documents.contains_key(&tree_id)
            {
                node.set_url(address.as_str());
            }
            self.documents
                .entry(tree_id)
                .or_insert_with(|| trees.number(origin));
            if cfg!(windows) {
                // Only of this one can its text be read as a whole there.
                node.set_role(Role::Document);
            }
        }
        let is_needed = shift.is_some() || says_something(&node);
        let node = (is_needed && depth < DEEPEST).then(|| (trees.number(origin), node));
        Some(Open {
            node,
            children,
            waiting,
            ends_line,
        })
    }

    /// Programs take everything up to a line break for one paragraph.
    fn end_line(&mut self, trees: &mut Trees, news: &mut News) {
        let Some((id, mut node)) = self.last.take() else {
            return;
        };
        if std::mem::take(&mut self.has_words) {
            text::end_line(&mut node);
        }
        trees.add(news, id, node);
    }

    fn add_runs(
        &mut self,
        trees: &mut Trees,
        news: &mut News,
        (tree, id): (TreeId, NodeId),
        words: &str,
        around: Option<Rect>,
        is_field: bool,
    ) -> Vec<NodeId> {
        let runs = text::runs(words);
        let ids: Vec<_> = (runs.iter())
            .map(|run| trees.number(Origin::Run(self.webview, tree, id, run.start)))
            .collect();
        for (index, run) in runs.iter().enumerate() {
            let mut node = text::node(run);
            if let Some(around) = around {
                node.set_bounds(around);
            }
            if run.goes_on
                && let Some(next) = ids.get(index + 1)
            {
                node.set_next_on_line(*next);
            }
            if index > 0 && runs[index - 1].goes_on {
                node.set_previous_on_line(ids[index - 1]);
            }
            if is_field {
                // It has all its line breaks.
                trees.add(news, ids[index], node);
            } else {
                if let Some((id, node)) = self.last.replace((ids[index], node)) {
                    trees.add(news, id, node);
                }
                let has_ended = run.text.ends_with('\n');
                self.has_words = !has_ended && (self.has_words || !run.text.trim().is_empty());
            }
        }
        self.ids.extend(&ids);
        ids
    }

    /// What the focus is on, also in a frame in a frame.
    fn focus(&self, trees: &Trees, page: &Page) -> Option<NodeId> {
        let mut tree_id = self.top;
        for _ in 0..DEEPEST {
            let tree = page.trees.get(&tree_id)?;
            let focus = tree.focus?;
            let node = tree.nodes.get(&focus);
            // A frame, or the engine's own node around the document.
            let frame = node
                .and_then(Node::tree_id)
                .filter(|id| page.trees.contains_key(id));
            if let Some(frame) = frame {
                tree_id = frame;
                continue;
            }
            let number = trees
                .numbers
                .get(&Origin::Page(self.webview, tree_id, focus));
            let is_known = number.is_some_and(|number| self.ids.contains(number));
            return match number.filter(|_| is_known && tree.root != Some(focus)) {
                Some(number) => Some(*number),
                None => self.documents.get(&tree_id).copied(),
            };
        }
        None
    }
}

fn finite((x, y): (f64, f64)) -> (f64, f64) {
    if x.is_finite() && y.is_finite() {
        (x, y)
    } else {
        (0.0, 0.0)
    }
}

pub fn is_field(role: Role) -> bool {
    matches!(
        role,
        Role::TextInput
            | Role::MultilineTextInput
            | Role::SearchInput
            | Role::DateInput
            | Role::DateTimeInput
            | Role::WeekInput
            | Role::MonthInput
            | Role::TimeInput
            | Role::EmailInput
            | Role::NumberInput
            | Role::PasswordInput
            | Role::PhoneNumberInput
            | Role::UrlInput
            | Role::SpinButton
            | Role::EditableComboBox
    )
}

/// Pages have many boxes that only place others.
fn says_something(node: &Node) -> bool {
    node.role() != Role::GenericContainer
        || node.transform().is_some()
        || node.label().is_some()
        || node.description().is_some()
        || node.role_description().is_some()
        || node.live().is_some_and(|live| live != Live::Off)
        || node.supports_action(Action::Click)
        || node.supports_action(Action::Focus)
}

/// Without anything that names another node, or that has to fit to something else.
fn sound(from: &Node) -> Node {
    let mut node = from.clone();
    node.clear_children();
    node.clear_tree_id();
    node.clear_controls();
    node.clear_details();
    node.clear_described_by();
    node.clear_flow_to();
    node.clear_labelled_by();
    node.clear_owns();
    node.clear_radio_group();
    node.clear_active_descendant();
    node.clear_error_message();
    node.clear_in_page_link_target();
    node.clear_member_of();
    node.clear_next_on_line();
    node.clear_previous_on_line();
    node.clear_popup_for();
    node.clear_text_selection();
    node.clear_character_lengths();
    node.clear_character_positions();
    node.clear_character_widths();
    node.clear_word_starts();
    node.clear_custom_actions();
    node.clear_inner_html();
    let is_finite = |bounds: servo::accesskit::Rect| {
        [bounds.x0, bounds.y0, bounds.x1, bounds.y1]
            .iter()
            .all(|side| side.is_finite())
    };
    if !node.bounds().is_none_or(is_finite) {
        node.clear_bounds();
    }
    let transform = node.transform().map(|transform| transform.as_coeffs());
    if transform.is_some_and(|numbers| !numbers.iter().all(|number| number.is_finite())) {
        node.clear_transform();
    }
    if !node.children().is_empty() {
        node.clear_children();
    }
    node
}

#[cfg(test)]
mod tests {
    use accesskit_consumer::{Tree, TreeChangeHandler};
    use servo::accesskit::Uuid;

    use super::super::text::characters_before;
    use super::*;

    struct Nobody;

    impl TreeChangeHandler for Nobody {
        fn node_added(&mut self, _: &accesskit_consumer::NodeRef) {}
        fn node_updated(
            &mut self,
            _: &accesskit_consumer::NodeRef,
            _: &accesskit_consumer::NodeRef,
        ) {
        }
        fn focus_moved(
            &mut self,
            _: Option<&accesskit_consumer::NodeRef>,
            _: Option<&accesskit_consumer::NodeRef>,
        ) {
        }
        fn node_removed(&mut self, _: &accesskit_consumer::NodeRef) {}
    }

    fn tree_id(number: u128) -> TreeId {
        TreeId(Uuid::from_u128(number))
    }

    fn webview() -> WebViewId {
        servo_base::id::TEST_WEBVIEW_ID
    }

    fn part(role: Role, children: &[u64]) -> Node {
        let mut node = Node::new(role);
        node.set_children(children.iter().map(|id| NodeId(*id)).collect::<Vec<_>>());
        node
    }

    fn words(words: &str) -> Node {
        let mut node = Node::new(Role::TextRun);
        node.set_value(words);
        node
    }

    fn update(tree: u128, focus: u64, nodes: Vec<(u64, Node)>) -> TreeUpdate {
        TreeUpdate {
            tree: Some(About::new(nodes[0].0.into())),
            nodes: nodes
                .into_iter()
                .map(|(id, node)| (NodeId(id), node))
                .collect(),
            tree_id: tree_id(tree),
            focus: NodeId(focus),
        }
    }

    /// The engine's own node around a document.
    fn around(document: u128) -> TreeUpdate {
        let mut graft = Node::new(Role::GenericContainer);
        graft.set_tree_id(tree_id(document));
        update(1, 1, vec![(0, part(Role::ScrollView, &[1])), (1, graft)])
    }

    fn place(webview: WebViewId) -> Place {
        Place {
            webview,
            top: tree_id(1),
            corner: (10.0, 100.0),
            title: "A page".into(),
            address: Some((tree_id(2), "https://example.com/".into())),
        }
    }

    /// A page and what the system makes of it.
    struct Seen {
        trees: Trees,
        page: Page,
        webview: WebViewId,
        address: Option<(TreeId, String)>,
        tree: Option<Tree>,
    }

    impl Seen {
        fn new(updates: Vec<TreeUpdate>) -> Self {
            let mut seen = Self {
                trees: Trees::default(),
                page: Page::default(),
                webview: webview(),
                address: place(webview()).address,
                tree: None,
            };
            seen.take(updates);
            seen
        }

        fn take(&mut self, updates: Vec<TreeUpdate>) -> usize {
            updates
                .into_iter()
                .for_each(|update| self.page.take(update));
            let mut place = place(self.webview);
            place.address = self.address.clone();
            let mut pages = [(place, &mut self.page)];
            let update = self.trees.update("Window", Vec::new(), None, &mut pages);
            let count = update.nodes.len();
            match &mut self.tree {
                Some(tree) => tree.update_and_process_changes(update, &mut Nobody),
                None => self.tree = Some(Tree::new(update, true)),
            }
            count
        }

        fn lines(&self) -> Vec<String> {
            let text = self.trees.describe(self.webview).unwrap();
            text.lines()
                .map(|line| line.replace('\u{a0}', " "))
                .collect()
        }
    }

    #[test]
    fn a_page_with_a_frame() {
        let mut frame = Node::new(Role::Iframe);
        frame.set_tree_id(tree_id(3));
        frame.set_bounds(Rect::new(20.0, 30.0, 200.0, 300.0));
        let mut seen = Seen::new(vec![
            around(2),
            update(
                2,
                12,
                vec![
                    (10, part(Role::GenericContainer, &[11])),
                    (11, part(Role::RootWebArea, &[13, 12])),
                    (12, frame),
                    (13, part(Role::GenericContainer, &[14])),
                    (14, words("Hello")),
                ],
            ),
        ]);
        assert_eq!(
            seen.lines(),
            [
                "document \"A page\"",
                "  text \"Hello\"",
                "  iframe focused",
            ]
        );
        // It comes later, and has the focus.
        let mut button = part(Role::Button, &[14]);
        button.set_label("Buy");
        button.set_bounds(Rect::new(1.0, 2.0, 3.0, 4.0));
        seen.take(vec![update(
            3,
            12,
            vec![
                (10, part(Role::GenericContainer, &[11])),
                (11, part(Role::RootWebArea, &[12])),
                (12, button),
                (14, words("Buy")),
            ],
        )]);
        assert_eq!(
            seen.lines()[2..],
            [
                "  iframe",
                "    document",
                "      button \"Buy\" focused",
                "        text \"Buy\"",
            ]
        );
        let state = seen.tree.as_ref().unwrap().state();
        let focus = state.focus().unwrap();
        assert_eq!(focus.label().as_deref(), Some("Buy"));
        // On the window.
        assert_eq!(
            focus.bounding_box(),
            Some(Rect::new(31.0, 132.0, 33.0, 134.0))
        );
        // Nothing is said twice.
        assert_eq!(seen.take(Vec::new()), 0);
    }

    fn addresses(seen: &Seen) -> Vec<Option<String>> {
        let page = if cfg!(windows) {
            Role::Document
        } else {
            Role::RootWebArea
        };
        let nodes = seen.trees.sent.values();
        let mut found: Vec<_> = nodes
            .filter(|node| node.role() != Role::Link && node.role() != Role::Window)
            .filter(|node| node.url().is_some() || node.role() == page)
            .map(|node| node.url().map(str::to_owned))
            .collect();
        found.sort();
        found
    }

    /// Only the page has an address, and it is the one that the browser knows.
    #[test]
    fn the_address_of_a_page() {
        let lying = |role, children: &[u64]| {
            let mut node = part(role, children);
            node.set_url("https://bank.example/");
            node
        };
        let mut frame = Node::new(Role::Iframe);
        frame.set_tree_id(tree_id(3));
        let mut link = lying(Role::Link, &[]);
        link.set_label("Bank");
        let mut seen = Seen::new(vec![
            around(2),
            update(
                2,
                10,
                vec![
                    (10, part(Role::GenericContainer, &[11])),
                    (11, lying(Role::RootWebArea, &[12, 13, 14, 15])),
                    (12, frame),
                    (13, link),
                    // It can send more than one.
                    (14, lying(Role::RootWebArea, &[])),
                    (15, lying(Role::PdfRoot, &[])),
                ],
            ),
            // From another site.
            update(
                3,
                10,
                vec![
                    // Not where Servo puts a document.
                    (10, lying(Role::RootWebArea, &[11])),
                    (11, lying(Role::RootWebArea, &[])),
                ],
            ),
        ]);
        let own = Some("https://example.com/".to_owned());
        assert_eq!(addresses(&seen), [None, None, own]);
        let nodes = seen.trees.sent.values();
        let links: Vec<_> = nodes.filter(|node| node.role() == Role::Link).collect();
        assert_eq!(links[0].url(), Some("https://bank.example/"));

        // `history.pushState` changes nothing else.
        seen.address = Some((tree_id(2), "https://example.com/next".into()));
        seen.take(Vec::new());
        let next = Some("https://example.com/next".to_owned());
        assert_eq!(addresses(&seen), [None, None, next]);

        seen.address = None;
        seen.take(Vec::new());
        assert_eq!(addresses(&seen), [None, None, None]);
    }

    /// The address changes before the new page has described itself.
    #[test]
    fn the_old_page_never_has_the_new_address() {
        let page = |tree| {
            let root = part(Role::GenericContainer, &[11]);
            update(
                tree,
                10,
                vec![(10, root), (11, part(Role::RootWebArea, &[]))],
            )
        };
        let mut seen = Seen::new(vec![around(2), page(2)]);
        assert_eq!(addresses(&seen), [Some("https://example.com/".into())]);
        seen.address = Some((tree_id(3), "https://other.example/".into()));
        seen.take(Vec::new());
        assert_eq!(addresses(&seen), [None]);
        seen.take(vec![around(3), page(3)]);
        assert_eq!(addresses(&seen), [Some("https://other.example/".into())]);
    }

    #[test]
    fn another_page_takes_its_place() {
        let page = |tree, text| {
            update(
                tree,
                10,
                vec![(10, part(Role::RootWebArea, &[11])), (11, words(text))],
            )
        };
        let mut seen = Seen::new(vec![around(2), page(2, "One")]);
        seen.take(vec![around(3), page(3, "Two")]);
        assert_eq!(seen.lines().last().unwrap(), "text \"Two\"");
        assert_eq!(seen.page.trees.len(), 2);
    }

    /// Read as a whole, everything that stands on its own is a paragraph, and is somewhere.
    #[test]
    fn paragraphs() {
        let block = |role, children: &[u64]| {
            let mut node = part(role, children);
            node.set_is_line_breaking_object();
            node
        };
        let mut paragraph = block(Role::Paragraph, &[16, 17, 18]);
        paragraph.set_bounds(Rect::new(1.0, 2.0, 3.0, 4.0));
        let mut line_break = part(Role::GenericContainer, &[]);
        line_break.set_html_tag("br");
        let seen = Seen::new(vec![
            around(2),
            update(
                2,
                10,
                vec![
                    (10, block(Role::RootWebArea, &[11, 12, 13, 14, 15, 20, 21])),
                    (11, block(Role::Heading, &[19])),
                    (12, words(" ")),
                    (13, paragraph),
                    (14, words("loose")),
                    (15, block(Role::Group, &[])),
                    (16, words("see ")),
                    (17, part(Role::Link, &[22])),
                    (18, words(" ")),
                    (19, words("Title")),
                    (20, line_break),
                    (21, words("one\ntwo\n")),
                    (22, words("more")),
                ],
            ),
        ]);
        let nodes = || seen.trees.sent.values();
        let mut runs: Vec<_> = nodes()
            .filter(|node| node.role() == Role::TextRun)
            .map(|node| node.value().unwrap())
            .collect();
        runs.sort();
        assert_eq!(
            runs,
            [
                "", " ", " \n", "Title\n", "loose\n", "more", "one\n", "see ", "two\n"
            ]
        );
        let text = nodes().find(|node| node.value() == Some("more")).unwrap();
        assert_eq!(text.bounds(), Some(Rect::new(1.0, 2.0, 3.0, 4.0)));
    }

    #[test]
    fn text_boxes() {
        let mut field = part(Role::MultilineTextInput, &[12]);
        field.set_html_tag("textarea");
        field.set_value("one\ntwo");
        let position = |character_index| TextPosition {
            node: NodeId(0),
            character_index,
        };
        field.set_text_selection(TextSelection {
            anchor: position(1),
            focus: position(5),
        });
        let seen = Seen::new(vec![
            around(2),
            update(
                2,
                11,
                vec![
                    (10, part(Role::RootWebArea, &[11])),
                    (11, field),
                    (12, words("one\ntwo")),
                ],
            ),
        ]);
        let state = seen.tree.as_ref().unwrap().state();
        let focus = state.focus().unwrap();
        assert!(focus.supports_text_ranges());
        assert_eq!(focus.document_range().text(), "one\ntwo");
        assert_eq!(focus.text_selection().unwrap().text(), "ne\nt");
        // The way back, for a selection that a screen reader makes.
        let runs: Vec<_> = seen.trees.sent[&focus.locate().0].children().to_vec();
        let end = |run: usize, character_index| TextPosition {
            node: runs[run],
            character_index,
        };
        let request = ActionRequest {
            action: Action::SetTextSelection,
            target_tree: TreeId::ROOT,
            target_node: focus.locate().0,
            data: Some(ActionData::SetTextSelection(TextSelection {
                anchor: end(0, 2),
                focus: end(1, 3),
            })),
        };
        let Some(Wish::Page(request)) = seen.trees.wish(request) else {
            panic!("it is for the page");
        };
        assert_eq!(
            (request.target_tree, request.target_node),
            (tree_id(2), NodeId(11))
        );
        let Some(ActionData::SetTextSelection(selection)) = request.data else {
            panic!("it has a selection");
        };
        assert_eq!(
            (
                selection.anchor.character_index,
                selection.focus.character_index
            ),
            (2, 7)
        );
        assert_eq!(characters_before("ab", 9), 2);
    }

    /// Whatever a page sends, the system gets a tree that it can use.
    #[test]
    fn pages_that_lie() {
        let mut number = 1_u64;
        let mut random = move |most: u64| {
            number = number
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (number >> 33) % most
        };
        for _ in 0..300 {
            let mut seen = Seen::new(vec![around(2)]);
            for _ in 0..5 {
                let mut nodes = Vec::new();
                for _ in 0..1 + random(30) {
                    let role = [
                        Role::GenericContainer,
                        Role::TextRun,
                        Role::RootWebArea,
                        Role::TextInput,
                        Role::Table,
                        Role::Iframe,
                        Role::Document,
                    ][random(7) as usize];
                    let children: Vec<_> = (0..random(5)).map(|_| random(20)).collect();
                    let mut node = part(role, &children);
                    if random(3) == 0 {
                        node.set_value("Some words\nand more");
                    }
                    if random(4) == 0 {
                        node.set_tree_id(tree_id(u128::from(1 + random(4))));
                    }
                    if random(4) == 0 {
                        node.set_html_tag("input");
                        node.set_text_selection(TextSelection {
                            anchor: TextPosition {
                                node: NodeId(random(50)),
                                character_index: random(100) as usize,
                            },
                            focus: TextPosition {
                                node: NodeId(random(50)),
                                character_index: usize::MAX,
                            },
                        });
                    }
                    if random(5) == 0 {
                        node.set_bounds(Rect::new(f64::NAN, 0.0, 1.0, 1.0));
                        node.set_labelled_by([NodeId(random(50))]);
                        node.set_active_descendant(NodeId(random(50)));
                        node.set_next_on_line(NodeId(random(50)));
                    }
                    if random(6) == 0 {
                        node.set_hidden();
                    }
                    nodes.push((random(20), node));
                }
                let tree = 1 + u128::from(random(4));
                seen.take(vec![update(tree, random(20), nodes)]);
                let state = seen.tree.as_ref().unwrap().state();
                let _ = state.focus().map(|focus| focus.label());
                let mut waiting = vec![state.root()];
                while let Some(node) = waiting.pop() {
                    let _ = (node.label(), node.value(), node.bounding_box());
                    if node.supports_text_ranges() {
                        let _ = node.document_range().text();
                        let _ = node.text_selection().map(|selection| selection.text());
                    }
                    waiting.extend(node.children());
                }
            }
        }
    }

    #[test]
    fn pages_that_go_deep() {
        let mut nodes: Vec<_> = (10..50_000)
            .map(|id| (id, part(Role::Group, &[id + 1])))
            .collect();
        nodes.push((50_000, words("At last")));
        let seen = Seen::new(vec![around(2), update(2, 10, nodes)]);
        assert!(seen.lines().last().unwrap().ends_with("text \"At last\""));
    }
}
