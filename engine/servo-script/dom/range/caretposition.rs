/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::reflector::{Reflector, reflect_dom_object};

use crate::dom::bindings::codegen::Bindings::CaretPositionBinding::CaretPositionMethods;
use crate::dom::bindings::codegen::Bindings::RangeBinding::RangeMethods;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::geometry::domrect::DOMRect;
use crate::dom::node::{Node, NodeTraits};
use crate::dom::range::Range;

/// Added for Sanderling: <https://drafts.csswg.org/cssom-view/#caretposition>
#[dom_struct]
pub(crate) struct CaretPosition {
    reflector_: Reflector,
    node: Dom<Node>,
    offset: u32,
}

impl CaretPosition {
    pub(crate) fn new(cx: &mut JSContext, node: &Node, offset: u32) -> DomRoot<CaretPosition> {
        reflect_dom_object(
            cx,
            Box::new(CaretPosition {
                reflector_: Reflector::new(),
                node: Dom::from_ref(node),
                offset,
            }),
            &*node.owner_window(),
        )
    }
}

impl CaretPositionMethods<crate::DomTypeHolder> for CaretPosition {
    /// <https://drafts.csswg.org/cssom-view/#dom-caretposition-offsetnode>
    fn OffsetNode(&self) -> DomRoot<Node> {
        DomRoot::from_ref(&self.node)
    }

    /// <https://drafts.csswg.org/cssom-view/#dom-caretposition-offset>
    fn Offset(&self) -> u32 {
        self.offset
    }

    /// <https://drafts.csswg.org/cssom-view/#dom-caretposition-getclientrect>
    fn GetClientRect(&self, cx: &mut JSContext) -> Option<DomRoot<DOMRect>> {
        // The content may have become shorter since.
        if self.offset > self.node.len() {
            return None;
        }
        let document = self.node.owner_document();
        let range = Range::new(cx, &document, &self.node, self.offset, &self.node, self.offset);
        Some(range.GetBoundingClientRect(cx))
    }
}
