/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

// Added for Sanderling. A PDF file for the page that shows it. Only the script of that page gets one.
// What does not work is rejected with a text: "password", "locked", "broken" or "page".
[Exposed=Window, LegacyNoInterfaceObject]
interface PdfFile {
  // How many bytes have arrived.
  readonly attribute unsigned long long received;
  // Waits for the whole file. The answer is JSON, see pdf/src/document.rs.
  [NewObject] Promise<DOMString> open(DOMString password);
  // The text and links of a page, as JSON. `turns` is how often it was turned to the right.
  [NewObject] Promise<DOMString> read(unsigned long page, unsigned long turns);
  // A part of a page. The last four are in pixels of the picture.
  [NewObject] Promise<ImageBitmap> draw(unsigned long page, unsigned long turns, double scale,
    unsigned long left, unsigned long top, unsigned long width, unsigned long height);
  // A whole page for paper, as a `data:` address.
  [NewObject] Promise<DOMString> print(unsigned long page, unsigned long turns, double scale);
  // Fills in the fields of its form, from JSON with their keys. All others are as they came. The
  // answer is JSON with the keys of those whose letters the pictures do not show.
  [NewObject] Promise<DOMString> fill(DOMString values);
  // The file itself, as it was filled in last.
  [NewObject] Promise<Blob> file();
};
