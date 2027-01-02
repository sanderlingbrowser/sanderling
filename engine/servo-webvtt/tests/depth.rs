/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use servo_webvtt::cue::text::{
    DEEPEST, WebVTTNodeObject, WebVTTNodeObjectKind, webvtt_cue_text_parsing_rules,
};

fn depth(node: &WebVTTNodeObject) -> usize {
    (node.children().iter()).map(|child| 1 + depth(child)).max().unwrap_or(0)
}

#[test]
fn tags_are_not_nested_without_end() {
    let many = 100_000;
    let text = format!("{}deep{}after", "<b>".repeat(many), "</b>".repeat(many));
    let result = webvtt_cue_text_parsing_rules(&text, None);
    assert_eq!(depth(&result), DEEPEST + 1);
    // What comes after all of them is outside of them again.
    let children = result.children();
    assert_eq!(children.len(), 2);
    assert_eq!(children[1].kind, WebVTTNodeObjectKind::Text("after".into()));
}
