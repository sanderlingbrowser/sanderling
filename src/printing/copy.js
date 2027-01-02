// Writes the page down as it is now, as HTML without scripts, so that a second page can be laid out
// for paper while the first stays as it is. Runs in the page as `(code)()`.
//
// The page that shows a PDF file (engine/servo-script/dom/pdf/viewer.js) takes longer, as it draws all
// pages first. Until it is done, the answer is [pages that are done, pages].
() => {
  const pdf = window[Symbol.for("sanderling.pdf")];
  if (pdf) return pdf.paper();

  dispatchEvent(new Event("beforeprint"));

  const rulesOf = (sheet) => {
    try {
      return [...sheet.cssRules].map((rule) => rule.cssText).join("\n");
    } catch {
      // From another site. Its link stays.
      return "";
    }
  };
  // Attributes keep a style's end tag from ending it early.
  const styleOf = (sheet) => {
    const style = document.createElement("style");
    style.textContent = rulesOf(sheet).replace(/<\/style/gi, "<\\/style");
    if (sheet.media?.mediaText) style.media = sheet.media.mediaText;
    return style;
  };
  const picture = (source, width, height) => {
    const canvas = document.createElement("canvas");
    canvas.width = width;
    canvas.height = height;
    canvas.getContext("2d").drawImage(source, 0, 0, width, height);
    return canvas.toDataURL();
  };
  // Puts an image in the place of something that only a script can draw.
  const replace = (from, to, width, height) => {
    const image = document.createElement("img");
    for (const { name, value } of from.attributes) {
      if (name !== "src" && !name.startsWith("on")) image.setAttribute(name, value);
    }
    image.src = picture(from, width, height);
    to.replaceWith(image);
  };

  // What the HTML of an element does not say about it.
  const describe = (from, to) => {
    switch (from.localName) {
      case "script":
      case "noscript":
        return to.remove();
      case "meta":
        if (/^(content-security-policy|refresh)$/i.test(from.httpEquiv)) to.remove();
        return;
      case "style":
        if (from.sheet) to.replaceWith(styleOf(from.sheet));
        return;
      case "link":
        if (from.sheet?.disabled) to.remove();
        return;
      case "input":
        if (from.type === "password" || from.type === "file") return;
        to.setAttribute("value", from.value);
        return to.toggleAttribute("checked", from.checked);
      case "textarea":
        to.textContent = from.value;
        return;
      case "option":
        return to.toggleAttribute("selected", from.selected);
      case "canvas":
        return from.width && from.height && replace(from, to, from.width, from.height);
      case "video":
        to.removeAttribute("autoplay");
        return from.videoWidth && replace(from, to, from.videoWidth, from.videoHeight);
      case "audio":
        return to.removeAttribute("autoplay");
      case "img":
        // The one that shows, which is most likely still in the cache.
        if (from.currentSrc) {
          to.removeAttribute("srcset");
          to.src = from.currentSrc;
        }
        return to.removeAttribute("loading");
      case "source":
        if (from.parentElement?.localName === "picture") to.remove();
        return;
      case "iframe":
        to.removeAttribute("loading");
        // Without scripts.
        return to.setAttribute("sandbox", "allow-same-origin");
    }
  };
  const copy = (from, to) => {
    // Before anything is taken out.
    const pairs = [];
    const collect = (from, to) => {
      const children = to.children;
      let index = 0;
      for (const child of from.children) pairs.push([child, children[index]]), collect(child, children[index++]);
    };
    collect(from, to);
    for (const [from, to] of pairs) {
      try {
        describe(from, to);
      } catch {
        // Such as a canvas with pictures of other sites, which cannot be read.
      }
      if (from.shadowRoot) {
        const root = document.createElement("template");
        root.setAttribute("shadowrootmode", "open");
        const inside = document.createElement("div");
        for (const node of from.shadowRoot.childNodes) inside.append(node.cloneNode(true));
        copy(from.shadowRoot, inside);
        for (const sheet of from.shadowRoot.adoptedStyleSheets ?? []) inside.append(styleOf(sheet));
        root.innerHTML = inside.innerHTML;
        to.prepend(root);
      }
    }
  };

  const from = document.documentElement;
  const to = from.cloneNode(true);
  copy(from, to);
  const head = to.querySelector("head") ?? to;
  for (const sheet of document.adoptedStyleSheets ?? []) head.append(styleOf(sheet));
  if (!to.querySelector("base[href]")) {
    const base = document.createElement("base");
    base.href = document.baseURI;
    head.prepend(base);
  }
  dispatchEvent(new Event("afterprint"));
  return (document.compatMode === "CSS1Compat" ? "<!DOCTYPE html>" : "") + to.outerHTML;
}
