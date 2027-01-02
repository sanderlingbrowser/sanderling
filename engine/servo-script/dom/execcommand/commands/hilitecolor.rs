/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use js::context::JSContext;

use crate::dom::bindings::str::DOMString;
use crate::dom::document::Document;
use crate::dom::execcommand::basecommand::{CommandName, color_for_command};
use crate::dom::selection::Selection;

/// <https://w3c.github.io/editing/docs/execCommand/#the-hilitecolor-command>
pub(crate) fn execute_hilitecolor_command(
    cx: &mut JSContext,
    document: &Document,
    selection: &Selection,
    value: DOMString,
) -> bool {
    // Step 1. If value is not a valid CSS color, prepend "#" to it.
    // Step 2. If value is still not a valid CSS color, or if it is currentColor, return false.
    // Sanderling: Servo only took colors such as "#0000ff".
    let Some(value) = color_for_command(value) else {
        return false;
    };
    // Step 3. Set the selection's value to value.
    selection.set_the_selection_value(cx, Some(value), CommandName::HiliteColor, document);
    // Step 4. Return true.
    true
}
