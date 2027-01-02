//! What pages have told about themselves so far. They send only what has changed.
//!
//! None of it is to be trusted: a page process can send anything. The tree that is made of it in
//! `tree.rs` is sound whatever is in here.

use std::cell::RefCell;
use std::collections::HashMap;

use servo::accesskit::{Node, NodeId, TreeId, TreeUpdate};
use servo::{WebView, WebViewId};

/// Pages with more frames are cut short.
const MOST_TREES: usize = 500;
/// The largest pages have about a hundred thousand.
pub const MOST_NODES: usize = 400_000;

thread_local! {
    /// What the engine has brought since a window has last looked. It all happens on one thread.
    static NEWS: RefCell<Vec<(WebViewId, TreeUpdate)>> = const { RefCell::new(Vec::new()) };
}

pub fn note(webview: &WebView, update: TreeUpdate) {
    NEWS.with_borrow_mut(|news| news.push((webview.id(), update)));
}

/// One document.
#[derive(Default)]
pub struct Tree {
    pub nodes: HashMap<NodeId, Node>,
    pub root: Option<NodeId>,
    pub focus: Option<NodeId>,
}

/// A page with all its frames.
#[derive(Default)]
pub struct Page {
    pub trees: HashMap<TreeId, Tree>,
    pub is_changed: bool,
    /// The document of the whole page.
    document: Option<TreeId>,
}

impl Page {
    /// Returns whether there was anything.
    pub fn take_news(&mut self, webview: WebViewId) -> bool {
        let news: Vec<_> = NEWS.with_borrow_mut(|news| {
            news.extract_if(.., |(from, _)| *from == webview)
                .map(|(_, update)| update)
                .collect()
        });
        let has_news = !news.is_empty();
        news.into_iter().for_each(|update| self.take(update));
        has_news
    }

    pub fn take(&mut self, update: TreeUpdate) {
        if !self.trees.contains_key(&update.tree_id) && self.trees.len() >= MOST_TREES {
            return;
        }
        let tree = self.trees.entry(update.tree_id).or_default();
        if let Some(about) = update.tree {
            tree.root = Some(about.root);
        }
        tree.focus = Some(update.focus);
        for (id, node) in update.nodes {
            if tree.nodes.len() < MOST_NODES || tree.nodes.contains_key(&id) {
                tree.nodes.insert(id, node);
            }
        }
        self.is_changed = true;
    }

    /// Whether the page itself has said something, and not only the engine about its place.
    pub fn has_document(&self, top: TreeId) -> bool {
        let document = self.document_of(top);
        document.is_some_and(|document| self.trees.contains_key(&document))
    }

    fn document_of(&self, top: TreeId) -> Option<TreeId> {
        self.trees.get(&top)?.nodes.values().find_map(Node::tree_id)
    }

    /// Forgets everything that the walk through the page has not come by. A frame that nobody knows
    /// the place of yet stays, because it says everything only once, unless its page has gone.
    pub fn tidy(&mut self, top: TreeId, seen: &HashMap<TreeId, std::collections::HashSet<NodeId>>) {
        let document = self.document_of(top);
        let has_moved_on = self.document.is_some() && document != self.document;
        if has_moved_on {
            self.trees
                .retain(|id, _| seen.contains_key(id) || Some(*id) == document);
        }
        if document.is_some_and(|document| self.trees.contains_key(&document)) {
            self.document = document;
        }
        for (id, tree) in &mut self.trees {
            if let Some(seen) = seen.get(id) {
                tree.nodes.retain(|id, _| seen.contains(id));
            }
        }
    }
}
