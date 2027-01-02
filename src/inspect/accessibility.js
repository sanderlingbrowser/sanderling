// Chrome's `Accessibility`: roles and names of what is on the page, worked out from the elements by
// the rules of HTML-AAM and accname, in short. Not from the tree that screen readers get.

const NAMED_BY_CONTENT = new Set(["button", "cell", "checkbox", "columnheader", "gridcell", "heading", "link",
  "menuitem", "menuitemcheckbox", "menuitemradio", "option", "radio", "row", "rowheader", "switch", "tab",
  "tooltip", "treeitem", "DisclosureTriangle"]);
/** Their children are only for the eyes. */
const WITHOUT_CHILDREN = new Set(["button", "checkbox", "image", "menuitemcheckbox", "menuitemradio", "meter",
  "option", "progressbar", "radio", "scrollbar", "separator", "slider", "switch", "tab", "textbox", "searchbox",
  "spinbutton"]);
const ROLES_OF_TAGS = {
  article: "article", aside: "complementary", blockquote: "blockquote", button: "button", caption: "caption",
  code: "code", datalist: "listbox", dd: "definition", details: "group", dfn: "term", dialog: "dialog",
  dt: "term", em: "emphasis", fieldset: "group", figcaption: "Figcaption", figure: "figure", h1: "heading",
  h2: "heading", h3: "heading", h4: "heading", h5: "heading", h6: "heading", hr: "separator", iframe: "Iframe",
  label: "LabelText", li: "listitem", main: "main", math: "math", menu: "list", meter: "meter", nav: "navigation",
  ol: "list", optgroup: "group", option: "option", output: "status", p: "paragraph", progress: "progressbar",
  search: "search", strong: "strong", summary: "DisclosureTriangle", svg: "img", table: "table", tbody: "rowgroup",
  td: "cell", textarea: "textbox", tfoot: "rowgroup", thead: "rowgroup", time: "time", tr: "row", ul: "list",
  audio: "Audio", video: "Video", canvas: "Canvas",
};
const ROLES_OF_FIELDS = {
  button: "button", checkbox: "checkbox", color: "ColorWell", date: "Date", email: "textbox", file: "button",
  image: "button", number: "spinbutton", password: "textbox", radio: "radio", range: "slider", reset: "button",
  search: "searchbox", submit: "button", tel: "textbox", text: "textbox", url: "textbox",
};
const isElement = (node) => node.nodeType === Node.ELEMENT_NODE;
const tidy = (text) => text.replace(/\s+/g, " ").trim();

function roleOf(element) {
  const own = element.getAttribute("role")?.trim().split(/\s+/)[0].toLowerCase();
  if (own) return own === "img" ? "image" : own === "presentation" ? "none" : own;
  const tag = element.localName;
  if (tag === "a" || tag === "area") return element.hasAttribute("href") ? "link" : "generic";
  if (tag === "img") return element.getAttribute("alt") === "" ? "none" : "image";
  if (tag === "input") {
    const role = ROLES_OF_FIELDS[element.type] ?? "textbox";
    return element.hasAttribute("list") && (role === "textbox" || role === "searchbox") ? "combobox" : role;
  }
  if (tag === "select") return element.multiple || element.size > 1 ? "listbox" : "combobox";
  if (tag === "th") return element.scope === "row" ? "rowheader" : "columnheader";
  if (tag === "header" || tag === "footer") {
    const isInside = element.closest("article, aside, main, nav, section");
    return isInside ? "generic" : tag === "header" ? "banner" : "contentinfo";
  }
  if (tag === "section" || tag === "form") return labelOf(element) ? (tag === "form" ? "form" : "region") : "generic";
  if (element === element.ownerDocument.documentElement) return "RootWebArea";
  return ROLES_OF_TAGS[tag] ?? "generic";
}

/** The children as they are shown: shadow trees in place, and slots with what is in them. */
function shownChildren(node) {
  const from = shadowOf(node) ?? node;
  const list = from instanceof HTMLSlotElement ? from.assignedNodes() : [];
  return list.length ? list : [...from.childNodes];
}

/** Whether it is there for nobody. `visibility` can be taken back by what is inside. */
function isGone(element) {
  if (element.getAttribute("aria-hidden") === "true") return true;
  if (/^(script|style|template|noscript|head|link|meta|title)$/.test(element.localName)) return true;
  return getComputedStyle(element).display === "none";
}

function labelOf(element) {
  const ids = element.getAttribute("aria-labelledby");
  if (ids) {
    const root = element.getRootNode();
    const found = ids.trim().split(/\s+/).map((id) => root.getElementById?.(id)).filter(Boolean);
    const text = tidy(found.map((other) => other.getAttribute("aria-label") || textIn(other)).join(" "));
    if (text) return text;
  }
  return tidy(element.getAttribute("aria-label") ?? "");
}

/** The text of all that is inside, with the names of pictures and controls. */
function textIn(element, depth = 0) {
  if (depth > 100) return "";
  let text = "";
  for (const child of shownChildren(element)) {
    if (isText(child)) text += child.data;
    if (!isElement(child) || isGone(child)) continue;
    const style = getComputedStyle(child);
    const space = style.display.startsWith("inline") || style.display === "contents" ? "" : " ";
    const own = labelOf(child) || (/^(img|input|select|textarea|svg)$/.test(child.localName) ? nameOf(child) : "");
    text += space + (own || textIn(child, depth + 1)) + space;
  }
  return text;
}

function nameOf(element, role = roleOf(element)) {
  const label = labelOf(element);
  if (label) return label;
  const tag = element.localName;
  if (role === "RootWebArea") return document.title;
  if (tag === "input" && /^(button|submit|reset)$/.test(element.type)) {
    const own = { submit: "Submit", reset: "Reset" }[element.type] ?? "";
    return tidy(element.value) || element.title || own;
  }
  if (tag === "img" || (tag === "input" && element.type === "image")) return tidy(element.alt) || tidy(element.title);
  if (/^(input|select|textarea|meter|progress|output|button)$/.test(tag) && element.labels?.length) {
    const text = tidy([...element.labels].map((other) => textIn(other)).join(" "));
    if (text) return text;
  }
  const first = { fieldset: "legend", figure: "figcaption", table: "caption", svg: "title" }[tag];
  const inside = first && [...element.children].find((child) => child.localName === first);
  if (inside) return tidy(inside.textContent);
  const text = NAMED_BY_CONTENT.has(role) ? tidy(textIn(element)) : "";
  return text || tidy(element.getAttribute("title") ?? "") || tidy(element.getAttribute("placeholder") ?? "");
}

function statesOf(element, role) {
  const list = [];
  const add = (name, type, value) => list.push({ name, value: { type, value } });
  const says = (name) => element.getAttribute(`aria-${name}`);
  if (element.disabled || says("disabled") === "true") add("disabled", "boolean", true);
  if (element.tabIndex >= 0) add("focusable", "booleanOrUndefined", true);
  if (element.getRootNode().activeElement === element) add("focused", "booleanOrUndefined", true);
  if (/^(textbox|searchbox|combobox)$/.test(role) && element.localName !== "select") add("editable", "token", "plaintext");
  const level = says("level") ?? /^h([1-6])$/.exec(element.localName)?.[1];
  if (role === "heading") add("level", "integer", Number(level ?? 2));
  if (/^(checkbox|radio|switch|menuitemcheckbox|menuitemradio)$/.test(role)) {
    const isMixed = element.indeterminate || says("checked") === "mixed";
    add("checked", "tristate", isMixed ? "mixed" : String(element.checked ?? says("checked") === "true"));
  }
  if (says("pressed")) add("pressed", "tristate", says("pressed"));
  const expanded = element.localName === "summary" ? String(!!element.parentElement?.open)
    : element.localName === "select" ? "false" : says("expanded");
  if (expanded === "true" || expanded === "false") add("expanded", "booleanOrUndefined", expanded === "true");
  if (role === "option" || role === "tab") add("selected", "booleanOrUndefined", element.selected ?? says("selected") === "true");
  if (element.required || says("required") === "true") add("required", "boolean", true);
  if (element.readOnly || says("readonly") === "true") add("readonly", "boolean", true);
  if (role === "dialog" && (says("modal") === "true" || element.matches(":modal"))) add("modal", "boolean", true);
  if (role === "link" && element.href) add("url", "string", String(element.href));
  return list;
}

function valueOf(element, role) {
  if (element.localName === "select") return element.selectedOptions[0]?.label ?? "";
  if (/^(textbox|searchbox|combobox|spinbutton|slider|Date|ColorWell)$/.test(role) && "value" in element) {
    return element.type === "password" ? "•".repeat(element.value.length) : element.value;
  }
  if (/^(progressbar|meter)$/.test(role) && "value" in element) return element.value;
  if (role === "textbox") return element.textContent;
  return element.getAttribute("aria-valuetext") ?? element.getAttribute("aria-valuenow") ?? undefined;
}

function described(node, parentId) {
  const id = String(idOf(node));
  const answer = { nodeId: id, ignored: false, parentId, backendDOMNodeId: Number(id), childIds: [] };
  if (!parentId) answer.frameId = frameOf();
  if (!isElement(node)) {
    const name = { type: "computedString", value: tidy(node.data) };
    return { ...answer, role: { type: "internalRole", value: "StaticText" }, name, properties: [] };
  }
  const role = roleOf(node);
  answer.role = { type: "role", value: role };
  answer.name = { type: "computedString", value: cut(nameOf(node, role)) };
  const description = node.getAttribute("aria-description") ||
    (node.getAttribute("aria-describedby") ?? "").split(/\s+/).filter(Boolean)
      .map((name) => node.getRootNode().getElementById?.(name)?.textContent ?? "").join(" ");
  if (tidy(description)) answer.description = { type: "computedString", value: tidy(description) };
  const value = valueOf(node, role);
  if (value !== undefined && value !== "") answer.value = { type: "string", value: cut(String(value)) };
  answer.properties = statesOf(node, role);
  return answer;
}

/** All below a node that counts, each with the one around it. Boxes without a meaning are left out. */
function treeFrom(top, { depth = -1, isWhole = false } = {}) {
  const list = [];
  const visit = (node, parent, level) => {
    let inner = parent;
    if (isElement(node)) {
      if (isGone(node)) return;
      const isHidden = getComputedStyle(node).visibility !== "visible";
      const role = roleOf(node);
      const isPlain = role === "generic" || role === "none";
      const counts = !isHidden && (isWhole || !isPlain || labelOf(node) || node.tabIndex >= 0);
      if (counts || !parent) {
        inner = described(node, parent?.nodeId);
        parent?.childIds.push(inner.nodeId);
        list.push(inner);
        level++;
        if (WITHOUT_CHILDREN.has(role) && !isWhole) return;
      }
    } else if (isText(node)) {
      if (isBlank(node) || (node.parentElement && getComputedStyle(node.parentElement).visibility !== "visible")) return;
      const text = described(node, parent?.nodeId);
      parent?.childIds.push(text.nodeId);
      list.push(text);
      return;
    }
    if (depth >= 0 && level > depth) return;
    for (const child of shownChildren(node)) visit(child, inner, level);
  };
  visit(top, undefined, 0);
  return list;
}

methods["Accessibility.getFullAXTree"] = ({ depth }) => ({ nodes: treeFrom(document.documentElement, { depth }) });
methods["Accessibility.getRootAXNode"] = () => ({ node: described(document.documentElement) });
methods["Accessibility.getPartialAXTree"] = (params) => ({ nodes: [described(nodeOf(params))] });

/** The elements that have a role and a name, both if both are given. */
methods["Accessibility.queryAXTree"] = (params) => {
  const top = nodeOf(params);
  const from = top.nodeType === Node.DOCUMENT_NODE ? top.documentElement : top;
  const fits = (node) => (params.role === undefined || node.role.value === params.role) &&
    (params.accessibleName === undefined || node.name.value === params.accessibleName);
  return { nodes: treeFrom(from, { isWhole: true }).filter(fits) };
};
