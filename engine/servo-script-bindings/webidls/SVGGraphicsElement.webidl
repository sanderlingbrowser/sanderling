/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

// https://svgwg.org/svg2-draft/types.html#InterfaceSVGGraphicsElement
//dictionary SVGBoundingBoxOptions {
//  boolean fill = true;
//  boolean stroke = false;
//  boolean markers = false;
//  boolean clipped = false;
//};

[Exposed=Window, Abstract]
interface SVGGraphicsElement : SVGElement {
  [SameObject] readonly attribute SVGAnimatedTransformList transform;

  // TODO: SVGBoundingBoxOptions. Without them, only the fill counts.
  [NewObject] DOMRect getBBox();
  [NewObject] DOMMatrix? getCTM();
  [NewObject] DOMMatrix? getScreenCTM();

  // From SVGTests.
  [SameObject] readonly attribute SVGStringList requiredExtensions;
  [SameObject] readonly attribute SVGStringList systemLanguage;
};

