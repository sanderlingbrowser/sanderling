/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

// https://drafts.css-houdini.org/css-typed-om-1/#numeric-value
typedef (double or CSSNumericValue) CSSNumberish;

enum CSSNumericBaseType {
  "length",
  "angle",
  "time",
  "frequency",
  "resolution",
  "flex",
  "percent",
};

dictionary CSSNumericType {
  long length;
  long angle;
  long time;
  long frequency;
  long resolution;
  long flex;
  long percent;
  CSSNumericBaseType percentHint;
};

[Exposed=(Window,Worker,PaintWorklet)]
interface CSSNumericValue : CSSStyleValue {
  [Throws] CSSNumericValue add(CSSNumberish... values);
  [Throws] CSSNumericValue sub(CSSNumberish... values);
  [Throws] CSSNumericValue mul(CSSNumberish... values);
  [Throws] CSSNumericValue div(CSSNumberish... values);
  [Throws] CSSNumericValue min(CSSNumberish... values);
  [Throws] CSSNumericValue max(CSSNumberish... values);

  boolean equals(CSSNumberish... value);

  [Throws] CSSUnitValue to(USVString unit);
  [Throws] CSSMathSum toSum(USVString... units);
  CSSNumericType type();

  [Exposed=Window, Throws] static CSSNumericValue parse(USVString cssText);
};

// https://drafts.css-houdini.org/css-typed-om-1/#complex-numeric
enum CSSMathOperator {
  "sum",
  "product",
  "negate",
  "invert",
  "min",
  "max",
  "clamp",
};

[Exposed=(Window,Worker,PaintWorklet)]
interface CSSMathValue : CSSNumericValue {
  readonly attribute CSSMathOperator operator;
};

[Exposed=(Window,Worker,PaintWorklet)]
interface CSSMathSum : CSSMathValue {
  [Throws] constructor(CSSNumberish... args);
  readonly attribute CSSNumericArray values;
};

[Exposed=(Window,Worker,PaintWorklet)]
interface CSSMathProduct : CSSMathValue {
  [Throws] constructor(CSSNumberish... args);
  readonly attribute CSSNumericArray values;
};

[Exposed=(Window,Worker,PaintWorklet)]
interface CSSMathMin : CSSMathValue {
  [Throws] constructor(CSSNumberish... args);
  readonly attribute CSSNumericArray values;
};

[Exposed=(Window,Worker,PaintWorklet)]
interface CSSMathMax : CSSMathValue {
  [Throws] constructor(CSSNumberish... args);
  readonly attribute CSSNumericArray values;
};

[Exposed=(Window,Worker,PaintWorklet)]
interface CSSMathNegate : CSSMathValue {
  [Throws] constructor(CSSNumberish arg);
  readonly attribute CSSNumericValue value;
};

[Exposed=(Window,Worker,PaintWorklet)]
interface CSSMathInvert : CSSMathValue {
  [Throws] constructor(CSSNumberish arg);
  readonly attribute CSSNumericValue value;
};

[Exposed=(Window,Worker,PaintWorklet)]
interface CSSMathClamp : CSSMathValue {
  [Throws] constructor(CSSNumberish lower, CSSNumberish value, CSSNumberish upper);
  readonly attribute CSSNumericValue lower;
  readonly attribute CSSNumericValue value;
  readonly attribute CSSNumericValue upper;
};
