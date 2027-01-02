/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */
/*
 * The origin of this IDL file is
 * https://dom.spec.whatwg.org/#interface-processinginstruction
 */

[Exposed=Window]
interface ProcessingInstruction : CharacterData {
  [Throws] constructor(DOMString target, optional DOMString data = "");

  [Constant]
  readonly attribute DOMString target;

  boolean hasAttributes();
  sequence<DOMString> getAttributeNames();
  DOMString? getAttribute(DOMString name);
  [Throws] undefined setAttribute(DOMString name, DOMString value);
  undefined removeAttribute(DOMString name);
  [Throws] boolean toggleAttribute(DOMString name, optional boolean force);
  boolean hasAttribute(DOMString name);
};
