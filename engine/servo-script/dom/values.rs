/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use style::attr::{AttrValue, parse_unsigned_integer};
use style::str::HTML_SPACE_CHARACTERS;

use crate::dom::bindings::str::DOMString;

// https://html.spec.whatwg.org/multipage#reflecting-content-attributes-in-idl-attributes:idl-unsigned-long
// https://html.spec.whatwg.org/multipage#limited-to-only-non-negative-numbers-greater-than-zero
pub(crate) const UNSIGNED_LONG_MAX: u32 = 2147483647;

/// Sanderling: an attribute that is an unsigned number "clamped to the range" from `min` to `max`.
/// A number that is too large for its type is clamped as well.
///
/// <https://html.spec.whatwg.org/multipage/#clamped-to-the-range>
pub(crate) fn clamped_uint_attribute(
    value: DOMString,
    default: u32,
    min: u32,
    max: u32,
) -> AttrValue {
    let value = String::from(value);
    let number = parse_unsigned_integer(value.chars()).unwrap_or_else(|_| {
        let start = value.trim_start_matches(HTML_SPACE_CHARACTERS);
        let start = start.strip_prefix('+').unwrap_or(start);
        if start.starts_with(|character: char| character.is_ascii_digit()) {
            max
        } else {
            default
        }
    });
    AttrValue::UInt(value.into(), number.clamp(min, max))
}
