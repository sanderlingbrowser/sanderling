/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

// https://drafts.css-houdini.org/css-typed-om-1/#transformvalue-objects
[Exposed=(Window,Worker,PaintWorklet)]
interface CSSTransformValue : CSSStyleValue {
  [Throws] constructor(sequence<CSSTransformComponent> transforms);
  iterable<CSSTransformComponent>;
  readonly attribute unsigned long length;
  getter CSSTransformComponent (unsigned long index);
  [Throws] setter undefined (unsigned long index, CSSTransformComponent val);

  readonly attribute boolean is2D;
  [Throws] DOMMatrix toMatrix();
};

typedef (CSSNumericValue or CSSKeywordish) CSSPerspectiveValue;

[Exposed=(Window,Worker,PaintWorklet)]
interface CSSTransformComponent {
  stringifier;
  attribute boolean is2D;
  [Throws] DOMMatrix toMatrix();
};

[Exposed=(Window,Worker,PaintWorklet)]
interface CSSTranslate : CSSTransformComponent {
  [Throws] constructor(CSSNumericValue x, CSSNumericValue y, optional CSSNumericValue z);
  [SetterThrows] attribute CSSNumericValue x;
  [SetterThrows] attribute CSSNumericValue y;
  [SetterThrows] attribute CSSNumericValue z;
};

[Exposed=(Window,Worker,PaintWorklet)]
interface CSSRotate : CSSTransformComponent {
  [Throws] constructor(CSSNumericValue angle);
  [Throws] constructor(CSSNumberish x, CSSNumberish y, CSSNumberish z, CSSNumericValue angle);
  [SetterThrows] attribute CSSNumberish x;
  [SetterThrows] attribute CSSNumberish y;
  [SetterThrows] attribute CSSNumberish z;
  [SetterThrows] attribute CSSNumericValue angle;
};

[Exposed=(Window,Worker,PaintWorklet)]
interface CSSScale : CSSTransformComponent {
  [Throws] constructor(CSSNumberish x, CSSNumberish y, optional CSSNumberish z);
  [SetterThrows] attribute CSSNumberish x;
  [SetterThrows] attribute CSSNumberish y;
  [SetterThrows] attribute CSSNumberish z;
};

[Exposed=(Window,Worker,PaintWorklet)]
interface CSSSkew : CSSTransformComponent {
  [Throws] constructor(CSSNumericValue ax, CSSNumericValue ay);
  [SetterThrows] attribute CSSNumericValue ax;
  [SetterThrows] attribute CSSNumericValue ay;
};

[Exposed=(Window,Worker,PaintWorklet)]
interface CSSSkewX : CSSTransformComponent {
  [Throws] constructor(CSSNumericValue ax);
  [SetterThrows] attribute CSSNumericValue ax;
};

[Exposed=(Window,Worker,PaintWorklet)]
interface CSSSkewY : CSSTransformComponent {
  [Throws] constructor(CSSNumericValue ay);
  [SetterThrows] attribute CSSNumericValue ay;
};

[Exposed=(Window,Worker,PaintWorklet)]
interface CSSPerspective : CSSTransformComponent {
  [Throws] constructor(CSSPerspectiveValue length);
  [SetterThrows] attribute CSSPerspectiveValue length;
};

dictionary CSSMatrixComponentOptions {
  boolean is2D;
};

[Exposed=(Window,Worker,PaintWorklet)]
interface CSSMatrixComponent : CSSTransformComponent {
  constructor(DOMMatrixReadOnly matrix, optional CSSMatrixComponentOptions options = {});
  attribute DOMMatrix matrix;
};
