// Styles: `CSS.*`. The engine says which rules count, and this says what is in them.

/** Rules and inline styles that the browser knows, by id. */
let styles = new Map();
let styleIds = new WeakMap();
let lastStyle = 0;
/** What the user has made of a style, with the properties that are switched off. */
let edited = new WeakMap();
/** A stylesheet for the user's own rules, for each document and shadow tree. Pages cannot see it. */
let ownSheets = new WeakMap();

function forgetStyles() {
  styles = new Map();
  styleIds = new WeakMap();
  edited = new WeakMap();
}
starters.push(forgetStyles, () => (ownSheets = new WeakMap()));
stoppers.push(forgetStyles);

/** `holder` is a rule or an element. */
function styleIdOf(holder) {
  let id = styleIds.get(holder);
  if (id === undefined) {
    id = String(nextId - (nextId % 2 ** 32)) + "." + ++lastStyle;
    styleIds.set(holder, id);
    styles.set(id, holder);
  }
  return id;
}

function holderOf(id) {
  const holder = styles.get(id);
  if (!holder) throw new Error("No style sheet with given id found");
  return holder;
}

/** Splits the text of declarations where `;` is not in a text, brackets or a comment. A comment
 * with a declaration in it is one that is switched off. */
function parseDeclarations(text) {
  const found = [];
  let start = 0;
  let depth = 0;
  const add = (part, disabled) => {
    const colon = part.indexOf(":");
    if (colon < 1) return;
    let name = part.slice(0, colon).trim();
    if (!name.startsWith("--")) name = name.toLowerCase();
    let value = part.slice(colon + 1).trim();
    const important = /!\s*important\s*$/i.test(value);
    if (important) value = value.replace(/!\s*important\s*$/i, "").trim();
    if (/^-?[\w-]+$/.test(name) || name.startsWith("--")) found.push({ name, value, important, disabled });
  };
  for (let i = 0; i < text.length; i++) {
    const c = text[i];
    if (c === "\\") {
      i++;
    } else if (c === '"' || c === "'") {
      for (i++; i < text.length && text[i] !== c; i++) if (text[i] === "\\") i++;
    } else if (c === "/" && text[i + 1] === "*") {
      const end = text.indexOf("*/", i + 2);
      const stop = end < 0 ? text.length : end;
      const before = text.slice(start, i);
      if (!before.trim()) {
        for (const inside of parseDeclarations(text.slice(i + 2, stop))) found.push({ ...inside, disabled: true });
        start = stop + 2;
      }
      i = stop + 1;
    } else if (c === "(" || c === "[" || c === "{") {
      depth++;
    } else if (c === ")" || c === "]" || c === "}") {
      depth--;
    } else if (c === ";" && depth <= 0) {
      add(text.slice(start, i), false);
      start = i + 1;
    }
  }
  add(text.slice(start), false);
  return found;
}

const probe = new CSSStyleSheet();
probe.replaceSync("a{}");
const probeStyle = probe.cssRules[0].style;
const parts = new Map();

/** The properties that one stands for, such as the four of `margin`. */
function longhandsOf(name, value) {
  if (name.startsWith("--")) return [name];
  let known = parts.get(name);
  if (!known) {
    probeStyle.cssText = "";
    probeStyle.setProperty(name, "initial");
    known = Array.from(probeStyle);
    if (!known.length) {
      probeStyle.setProperty(name, value);
      known = Array.from(probeStyle);
    }
    if (!known.length) return [];
    parts.set(name, known);
  }
  return known;
}

function isUnderstood({ name, value }) {
  if (name.startsWith("--")) return true;
  probeStyle.cssText = "";
  probeStyle.setProperty(name, value);
  return probeStyle.length > 0;
}

function propertiesOf(holder) {
  const now = holder.style.cssText;
  const known = edited.get(holder);
  if (known && known.text === now) return known.properties;
  edited.delete(holder);
  return parseDeclarations(now);
}

function styleOf(holder) {
  const id = styleIdOf(holder);
  return {
    styleSheetId: id,
    cssProperties: propertiesOf(holder).map((it) => ({
      ...it,
      parsedOk: it.disabled || isUnderstood(it),
      value: cut(it.value),
      isCut: it.value.length > LONGEST_VALUE,
    })),
  };
}

function setStyle(holder, text) {
  const properties = parseDeclarations(text);
  const active = properties.filter((it) => !it.disabled);
  holder.style.cssText = active
    .map(({ name, value, important }) => `${name}: ${value}${important ? " !important" : ""};`)
    .join(" ");
  if (holder instanceof Element && !holder.style.length) holder.removeAttribute("style");
  edited.set(holder, { text: holder.style.cssText, properties });
}

function sheetName(sheet) {
  if (!sheet) return "";
  if (ownSheets.get(document) === sheet || sheet.isOurs) return "inspector";
  if (sheet.href) return sheet.href;
  return sheet.ownerNode ? "<style>" : "constructed";
}

/** The conditions around a rule, the outermost first. */
function around(rule) {
  const found = [];
  for (let at = rule.parentRule; at; at = at.parentRule) {
    if (at instanceof CSSStyleRule) found.unshift(at.selectorText);
    else if (at instanceof CSSMediaRule) found.unshift("@media " + at.media.mediaText);
    else found.unshift(at.cssText.slice(0, Math.min(200, at.cssText.indexOf("{") >>> 0)).trim());
  }
  return found;
}

function ruleOf(rule) {
  return {
    rule: {
      ruleId: styleIdOf(rule),
      styleSheetId: styleIdOf(rule),
      selectorList: { text: cut(rule.selectorText, 2000), selectors: [] },
      origin: "regular",
      around: around(rule),
      sheet: cut(sheetName(rule.parentStyleSheet), 2000),
      style: styleOf(rule),
    },
  };
}

function matchedRules(element, pseudo = "") {
  const found = engine("matched", element, pseudo);
  if (found) return found;
  if (pseudo) return [];
  // It is not displayed, so the engine has no style for it. This order is only nearly right.
  const rules = [];
  const look = (list) => {
    for (const rule of list) {
      if (rule instanceof CSSMediaRule && !matchMedia(rule.media.mediaText).matches) continue;
      if (rule instanceof CSSStyleRule) {
        try {
          if (element.matches(rule.selectorText)) rules.unshift(rule);
        } catch {}
      }
      if (rule.cssRules) look(rule.cssRules);
    }
  };
  for (const sheet of engine("sheets", element) ?? []) look(engine("rules", sheet) ?? []);
  return rules;
}

const INHERITED = new Set(
  ("border-collapse border-spacing caption-side caret-color color color-scheme cursor direction " +
    "empty-cells font-family font-feature-settings font-kerning font-language-override " +
    "font-optical-sizing font-size font-size-adjust font-stretch font-style font-synthesis-weight " +
    "font-variant-alternates font-variant-caps font-variant-east-asian font-variant-ligatures " +
    "font-variant-numeric font-variant-position font-variation-settings font-weight hyphens " +
    "image-rendering letter-spacing line-break line-height list-style-image list-style-position " +
    "list-style-type orphans overflow-wrap pointer-events quotes tab-size text-align " +
    "text-align-last text-indent text-justify text-rendering text-shadow text-transform " +
    "text-wrap-mode text-underline-position user-select visibility white-space-collapse widows " +
    "word-break word-spacing writing-mode fill fill-opacity fill-rule stroke stroke-dasharray " +
    "stroke-dashoffset stroke-linecap stroke-linejoin stroke-miterlimit stroke-opacity " +
    "stroke-width text-anchor clip-rule marker-start marker-mid marker-end paint-order")
    .split(" "),
);

/** Marks what something stronger takes the place of. `groups` are lists of styles, the strongest
 * first; those after the first group are of the elements around. */
function markOverridden(groups) {
  const taken = new Set();
  groups.forEach((group, index) => {
    for (const isImportant of [true, false]) {
      for (const style of group) {
        // In one style the last counts.
        for (const property of style.cssProperties.toReversed()) {
          if (property.disabled || property.important !== isImportant) continue;
          const all = longhandsOf(property.name, property.value);
          const names = index ? all.filter((name) => name.startsWith("--") || INHERITED.has(name)) : all;
          if (index && !names.length) {
            property.isNotInherited = true;
            continue;
          }
          property.overridden = names.length > 0 && names.every((name) => taken.has(name));
          if (property.parsedOk) for (const name of names) taken.add(name);
        }
      }
    }
  });
}

methods["CSS.enable"] = methods["CSS.disable"] = () => {};

methods["CSS.getMatchedStylesForNode"] = (params) => {
  let element = nodeOf(params);
  if (element.nodeType !== Node.ELEMENT_NODE) element = element.parentElement;
  if (!element) throw new Error("Node is not an element");
  const inlineOf = (it) => (it.style instanceof CSSStyleDeclaration ? styleOf(it) : undefined);
  const inlineStyle = inlineOf(element);
  const matchedCSSRules = matchedRules(element).map(ruleOf);
  const inherited = [];
  const groups = [[...(inlineStyle ? [inlineStyle] : []), ...matchedCSSRules.map((it) => it.rule.style)]];
  for (let around = outerOf(element); around; around = outerOf(around)) {
    if (around.nodeType !== Node.ELEMENT_NODE) continue;
    const entry = {
      nodeId: idOf(around),
      nodeName: around.localName + (around.id ? "#" + cut(around.id, 100) : ""),
      inlineStyle: inlineOf(around),
      matchedCSSRules: matchedRules(around).map(ruleOf),
    };
    inherited.push(entry);
    const inline = entry.inlineStyle ? [entry.inlineStyle] : [];
    groups.push([...inline, ...entry.matchedCSSRules.map((it) => it.rule.style)]);
  }
  markOverridden(groups);
  const pseudoElements = [];
  for (const pseudoType of ["before", "after"]) {
    const matches = matchedRules(element, pseudoType).map(ruleOf);
    if (!matches.length) continue;
    markOverridden([matches.map((it) => it.rule.style)]);
    pseudoElements.push({ pseudoType, matches });
  }
  return { inlineStyle, matchedCSSRules, pseudoElements, inherited };
};

methods["CSS.getComputedStyleForNode"] = (params) => {
  let element = nodeOf(params);
  if (element.nodeType !== Node.ELEMENT_NODE) element = element.parentElement;
  const style = getComputedStyle(element);
  const computedStyle = Array.from(style, (name) => ({ name, value: cut(style.getPropertyValue(name)) }));
  return { computedStyle };
};

/** The style's id stands for its place in a stylesheet. */
methods["CSS.setStyleTexts"] = ({ edits }) => ({
  styles: edits.map(({ styleSheetId, text }) => {
    const holder = holderOf(styleSheetId);
    setStyle(holder, text);
    return styleOf(holder);
  }),
});

methods["CSS.setRuleSelector"] = ({ styleSheetId, selector }) => {
  const rule = holderOf(styleSheetId);
  // Throws if it is not a selector. The rule would just stay as it was.
  document.createDocumentFragment().querySelector(selector.replaceAll("&", "a"));
  rule.selectorText = selector;
  return { selectorList: { text: rule.selectorText, selectors: [] } };
};

/** Ours: a new rule for this node, in a stylesheet that the page cannot see. */
methods["CSS.addRuleForNode"] = (params) => {
  const root = nodeOf(params).getRootNode();
  let sheet = ownSheets.get(root);
  if (!sheet) {
    sheet = new CSSStyleSheet();
    sheet.isOurs = true;
    ownSheets.set(root, sheet);
    root.adoptedStyleSheets = [...root.adoptedStyleSheets, sheet];
  }
  const index = sheet.insertRule(`${params.selector} {}`, sheet.cssRules.length);
  return ruleOf(sheet.cssRules[index]);
};
