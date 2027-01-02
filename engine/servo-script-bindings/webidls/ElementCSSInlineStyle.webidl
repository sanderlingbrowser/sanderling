/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//http://dev.w3.org/csswg/cssom/#elementcssinlinestyle

[Exposed=Window]
interface mixin ElementCSSInlineStyle {
  [SameObject, PutForwards=cssText] readonly attribute CSSStyleDeclaration style;
  // https://drafts.css-houdini.org/css-typed-om-1/#declared-stylepropertymap-objects
  [SameObject] readonly attribute StylePropertyMap attributeStyleMap;
};
