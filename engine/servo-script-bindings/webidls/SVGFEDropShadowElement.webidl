/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

// Added for Sanderling. https://drafts.csswg.org/filter-effects-1/#InterfaceSVGFEDropShadowElement
[Exposed=Window]
interface SVGFEDropShadowElement : SVGElement {
  [SameObject] readonly attribute SVGAnimatedString in1;
  [SameObject] readonly attribute SVGAnimatedNumber dx;
  [SameObject] readonly attribute SVGAnimatedNumber dy;
  [SameObject] readonly attribute SVGAnimatedNumber stdDeviationX;
  [SameObject] readonly attribute SVGAnimatedNumber stdDeviationY;
  [SameObject] readonly attribute SVGAnimatedLength x;
  [SameObject] readonly attribute SVGAnimatedLength y;
  [SameObject] readonly attribute SVGAnimatedLength width;
  [SameObject] readonly attribute SVGAnimatedLength height;
  [SameObject] readonly attribute SVGAnimatedString result;
  undefined setStdDeviation(float stdDeviationX, float stdDeviationY);
};
