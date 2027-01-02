/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

// https://svgwg.org/svg2-draft/types.html#InterfaceSVGLengthList
[Exposed=Window]
interface SVGLengthList {
  readonly attribute unsigned long length;
  readonly attribute unsigned long numberOfItems;

  [Throws] undefined clear();
  [Throws] SVGLength initialize(SVGLength newItem);
  [Throws] SVGLength getItem(unsigned long index);
  [Throws] SVGLength insertItemBefore(SVGLength newItem, unsigned long index);
  [Throws] SVGLength replaceItem(SVGLength newItem, unsigned long index);
  [Throws] SVGLength removeItem(unsigned long index);
  [Throws] SVGLength appendItem(SVGLength newItem);
  getter SVGLength (unsigned long index);
  [Throws] setter undefined (unsigned long index, SVGLength newItem);
};
