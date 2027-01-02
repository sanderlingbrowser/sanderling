/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

// https://drafts.css-houdini.org/css-typed-om-1/#the-stylepropertymap
[Exposed=(Window,Worker,PaintWorklet)]
interface StylePropertyMapReadOnly {
  iterable<USVString, sequence<CSSStyleValue>>;
  // Sanderling: really `(undefined or CSSStyleValue)`, which the code generator does not know.
  [Throws] any get(USVString property);
  [Throws] sequence<CSSStyleValue> getAll(USVString property);
  [Throws] boolean has(USVString property);
  readonly attribute unsigned long size;
};

[Exposed=Window]
interface StylePropertyMap : StylePropertyMapReadOnly {
  [CEReactions, Throws] undefined set(USVString property, (CSSStyleValue or USVString)... values);
  [CEReactions, Throws] undefined append(USVString property, (CSSStyleValue or USVString)... values);
  [CEReactions, Throws] undefined delete(USVString property);
  [CEReactions, Throws] undefined clear();
};
