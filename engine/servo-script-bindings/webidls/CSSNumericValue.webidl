/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

// https://drafts.css-houdini.org/css-typed-om-1/#numeric-value
// Sanderling: only what animations need.

typedef (double or CSSNumericValue) CSSNumberish;

[Exposed=Window]
interface CSSNumericValue : CSSStyleValue {
  [Throws] static CSSNumericValue parse(USVString cssText);
};
