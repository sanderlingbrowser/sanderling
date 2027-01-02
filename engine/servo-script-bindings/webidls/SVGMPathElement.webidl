/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

// Added for Sanderling. https://svgwg.org/specs/animations/#InterfaceSVGMPathElement
[Exposed=Window]
interface SVGMPathElement : SVGElement {
  // From SVGURIReference.
  [SameObject] readonly attribute SVGAnimatedString href;
};
