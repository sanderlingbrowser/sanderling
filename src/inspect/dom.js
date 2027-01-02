// The tree of the page: `DOM.*` and `Overlay.*`.

const LONGEST_VALUE = 10000;
const MOST_CHILDREN = 5000;
/** How long changes are collected before the browser hears of them. */
const CHANGES_WAIT = 100;

let observer;
/** Those whose children the browser has. */
let opened = new Set();
let changed;

const cut = (text, most = LONGEST_VALUE) => (text.length > most ? text.slice(0, most) + "…" : text);
const isBlank = (node) => node.nodeType === Node.TEXT_NODE && !/\S/.test(node.data);
const isText = (node) => node.nodeType === Node.TEXT_NODE || node.nodeType === Node.CDATA_SECTION_NODE;

function shadowOf(node) {
  return node.nodeType === Node.ELEMENT_NODE ? engine("shadow", node) : undefined;
}

/** What belongs below a node. Space between elements is left out, as in other browsers. */
function childrenOf(node) {
  const from = node instanceof HTMLTemplateElement ? node.content : node;
  const found = [];
  for (let child = from.firstChild; child && found.length < MOST_CHILDREN; child = child.nextSibling) {
    if (!isBlank(child)) found.push(child);
  }
  return found;
}

function countOf(node) {
  const from = node instanceof HTMLTemplateElement ? node.content : node;
  let count = 0;
  for (let child = from.firstChild; child && count < MOST_CHILDREN; child = child.nextSibling) {
    if (!isBlank(child)) count++;
  }
  return count;
}

function attributesOf(element) {
  const list = [];
  for (const { name, value } of element.attributes) list.push(name, cut(value));
  return list;
}

function describe(node, depth = 0) {
  const id = idOf(node);
  const answer = {
    nodeId: id,
    backendNodeId: id,
    nodeType: node.nodeType,
    nodeName: node.nodeName,
    localName: node.localName ?? "",
    nodeValue: cut(node.nodeValue ?? ""),
  };
  if (node.nodeType === Node.ELEMENT_NODE) {
    answer.attributes = attributesOf(node);
    if (node.localName === "iframe" || node.localName === "frame") {
      answer.frameId = node instanceof HTMLIFrameElement ? frameOf(node) : undefined;
    }
    if (node === node.ownerDocument.documentElement) {
      const outside = node.ownerDocument === document ? undefined : node.ownerDocument.defaultView?.frameElement;
      answer.frameId = node.ownerDocument === document ? frameOf() : outside ? frameOf(outside) : undefined;
    }
    const shadow = shadowOf(node);
    if (!shadow && node.localName.includes("-")) hosts.add(node);
    if (shadow) {
      answer.shadowRoots = [{ ...describe(shadow, depth), shadowRootType: shadow.mode }];
    }
  } else if (node.nodeType === Node.DOCUMENT_NODE) {
    answer.documentURL = answer.baseURL = node.URL;
  } else if (node.nodeType === Node.DOCUMENT_TYPE_NODE) {
    answer.publicId = node.publicId;
    answer.systemId = node.systemId;
  }
  if (node.nodeType === Node.ELEMENT_NODE || node.nodeType === Node.DOCUMENT_NODE ||
      node.nodeType === Node.DOCUMENT_FRAGMENT_NODE) {
    const count = (answer.childNodeCount = countOf(node));
    const children = depth !== 0 || count === 1 ? childrenOf(node) : undefined;
    // A single text comes along, so that it can show beside its element.
    if (children && (depth !== 0 || isText(children[0]))) {
      opened.add(node);
      watchTree(node);
      answer.children = children.map((child) => describe(child, depth - 1));
    }
  }
  return answer;
}

let watchedRoots = new WeakSet();
/** Those that may get a shadow tree later. No event tells of that. */
let hosts = new Set();

function watchTree(node) {
  const root = node.getRootNode();
  if (!observer || watchedRoots.has(root)) return;
  watchedRoots.add(root);
  observer.observe(root, { subtree: true, childList: true, attributes: true, characterData: true });
}

function lookForShadows() {
  for (const host of hosts) {
    const parent = host.parentNode ?? host.getRootNode();
    if (host.isConnected && !shadowOf(host)) continue;
    hosts.delete(host);
    if (host.isConnected && opened.has(parent)) {
      const nodes = childrenOf(parent).map((child) => describe(child));
      emit("DOM.setChildNodes", { parentId: idOf(parent), nodes });
    }
  }
}

function startObserving() {
  if (!observer) for (const wait of [300, 1500, 5000]) setTimeout(lookForShadows, wait);
  observer ??= new MutationObserver((records) => {
    if (!changed) {
      changed = { children: new Set(), attributes: new Map(), texts: new Set(), hasRemoved: false };
      setTimeout(tellChanges, CHANGES_WAIT);
    }
    for (const record of records) {
      if (record.type === "childList") {
        changed.children.add(record.target);
        changed.hasRemoved ||= record.removedNodes.length > 0;
      } else if (ids.has(record.target)) {
        if (record.type === "characterData") {
          changed.texts.add(record.target);
        } else {
          const names = changed.attributes.get(record.target) ?? new Set();
          names.add(record.attributeName);
          changed.attributes.set(record.target, names);
        }
      }
    }
  });
}

function tellChanges() {
  const { children, attributes, texts, hasRemoved } = changed;
  changed = undefined;
  if (!observer) return;
  lookForShadows();
  for (const [element, names] of attributes) {
    const nodeId = idOf(element);
    for (const name of names) {
      const value = element.getAttribute(name);
      if (value === null) emit("DOM.attributeRemoved", { nodeId, name });
      else emit("DOM.attributeModified", { nodeId, name, value: cut(value) });
    }
  }
  for (const text of texts) {
    emit("DOM.characterDataModified", { nodeId: idOf(text), characterData: cut(text.data) });
  }
  for (const parent of children) {
    if (!ids.has(parent) || !parent.isConnected) continue;
    if (opened.has(parent)) {
      const nodes = childrenOf(parent).map((child) => describe(child));
      emit("DOM.setChildNodes", { parentId: idOf(parent), nodes });
    } else {
      const childNodeCount = countOf(parent);
      emit("DOM.childNodeCountUpdated", { nodeId: idOf(parent), childNodeCount });
    }
  }
  if (hasRemoved) {
    for (const [id, node] of nodes) {
      if (!node.isConnected && !(node.getRootNode() instanceof DocumentFragment)) {
        nodes.delete(id);
        ids.delete(node);
        opened.delete(node);
      }
    }
  }
}

function stopLooking() {
  observer?.disconnect();
  observer = undefined;
  opened = new Set();
  watchedRoots = new WeakSet();
  hosts = new Set();
  engine("highlight");
}
starters.push(stopLooking);
stoppers.push(stopLooking);

methods["DOM.enable"] = startObserving;
methods["DOM.disable"] = stopLooking;

methods["DOM.getDocument"] = ({ depth = 2 }) => {
  startObserving();
  return { root: describe(document, depth < 0 ? 1000 : depth) };
};

methods["DOM.describeNode"] = (params) => ({ node: describe(nodeOf(params), params.depth ?? 0) });

methods["DOM.requestChildNodes"] = (params) => {
  const node = nodeOf(params);
  startObserving();
  const depth = params.depth < 0 ? 1000 : params.depth ?? 1;
  const nodes = describe(node, depth).children ?? [];
  emit("DOM.setChildNodes", { parentId: idOf(node), nodes });
};

const outerOf = (node) =>
  node.parentNode ?? (node instanceof ShadowRoot ? node.host : null);

/** Ours: all nodes from the document to this one, each with its children. */
methods["DOM.getNodePath"] = (params) => {
  startObserving();
  const path = [];
  for (let node = outerOf(nodeOf(params)); node; node = outerOf(node)) {
    path.unshift(describe(node, 1));
  }
  return { path };
};

/** The innermost element at a place. The place is that in the page's window. */
methods["DOM.getNodeForLocation"] = ({ x, y }) => {
  let found = document.elementFromPoint(x, y);
  for (let shadow = found && shadowOf(found); shadow; shadow = shadowOf(found)) {
    const inside = shadow.elementFromPoint(x, y);
    if (!inside || inside === found) break;
    found = inside;
  }
  if (!found) throw new Error("No node found at given location");
  const answer = { nodeId: idOf(found), backendNodeId: idOf(found) };
  if (found instanceof HTMLIFrameElement) {
    const { left, top } = found.getBoundingClientRect();
    answer.inside = {
      frameId: frameOf?.(found),
      x: x - left - found.clientLeft,
      y: y - top - found.clientTop,
    };
  }
  return answer;
};

methods["DOM.querySelector"] = (params) => {
  const found = nodeOf(params).querySelector(params.selector);
  return { nodeId: found ? idOf(found) : 0 };
};
methods["DOM.querySelectorAll"] = (params) => ({
  nodeIds: Array.from(nodeOf(params).querySelectorAll(params.selector), idOf),
});

/** What is found: elements by selector, and anything by text, name or attribute. */
const searches = new Map();
let lastSearch = 0;
const MOST_FOUND = 5000;

function* everything(root) {
  const walker = document.createTreeWalker(root);
  for (let node = walker.currentNode; node; node = walker.nextNode()) {
    yield node;
    const shadow = shadowOf(node);
    if (shadow) yield* everything(shadow);
  }
}

methods["DOM.performSearch"] = ({ query }) => {
  const wanted = query.trim().toLowerCase();
  const found = [];
  if (wanted) {
    for (const node of everything(document)) {
      let is = false;
      if (node.nodeType === Node.ELEMENT_NODE) {
        try {
          is = node.matches(query);
        } catch {}
        is ||= Array.prototype.some.call(node.attributes, ({ name, value }) =>
          `${name}="${value}"`.toLowerCase().includes(wanted));
      } else {
        is = !!node.nodeValue?.toLowerCase().includes(wanted);
      }
      if (is && found.push(node) >= MOST_FOUND) break;
    }
  }
  const searchId = String(++lastSearch);
  searches.clear();
  searches.set(searchId, found);
  return { searchId, resultCount: found.length };
};
methods["DOM.getSearchResults"] = ({ searchId, fromIndex, toIndex }) => ({
  nodeIds: (searches.get(searchId) ?? []).slice(fromIndex, toIndex).map(idOf),
});
methods["DOM.discardSearchResults"] = ({ searchId }) => void searches.delete(searchId);
stoppers.push(() => searches.clear());

// Changes

methods["DOM.setAttributeValue"] = (params) => nodeOf(params).setAttribute(params.name, params.value);
methods["DOM.removeAttribute"] = (params) => nodeOf(params).removeAttribute(params.name);

/** Takes the place of the attribute `name`, or adds to the others without one. */
methods["DOM.setAttributesAsText"] = (params) => {
  const element = nodeOf(params);
  const parsed = new DOMParser().parseFromString(`<i ${params.text}></i>`, "text/html").body.firstChild;
  if (!parsed || parsed.localName !== "i") throw new Error("Could not parse value as attributes");
  const names = [];
  for (const { name, value } of Array.from(parsed.attributes)) {
    element.setAttribute(name, value);
    names.push(name);
  }
  if (params.name && !names.includes(params.name)) element.removeAttribute(params.name);
};
methods["DOM.setNodeValue"] = (params) => {
  nodeOf(params).nodeValue = params.value;
};
methods["DOM.removeNode"] = (params) => nodeOf(params).remove();
methods["DOM.getOuterHTML"] = (params) => {
  const node = nodeOf(params);
  if (node.outerHTML !== undefined) return { outerHTML: node.outerHTML };
  return { outerHTML: new XMLSerializer().serializeToString(node) };
};
methods["DOM.setOuterHTML"] = (params) => {
  nodeOf(params).outerHTML = params.outerHTML;
};
methods["DOM.scrollIntoViewIfNeeded"] = (params) => {
  const node = nodeOf(params);
  const element = node.nodeType === Node.ELEMENT_NODE ? node : node.parentElement;
  const box = element?.getBoundingClientRect();
  if (!box) return;
  const isInView = box.bottom > 0 && box.right > 0 && box.top < innerHeight && box.left < innerWidth;
  // A frame does not know whether it can be seen itself.
  if (parent !== window) element.scrollIntoView({ block: "nearest", inline: "nearest" });
  else if (!isInView) element.scrollIntoView({ block: "center", inline: "nearest" });
};

/** Ours: a short selector that leads to this element and to no other in its tree. */
methods["DOM.getSelector"] = (params) => {
  const element = nodeOf(params);
  const root = element.getRootNode();
  const isOnly = (selector) => {
    const found = root.querySelectorAll(selector);
    return found.length === 1 && found[0] === element;
  };
  let selector = "";
  for (let at = element; at?.nodeType === Node.ELEMENT_NODE; at = at.parentElement) {
    const name = CSS.escape(at.localName);
    if (at.id && isOnly(`#${CSS.escape(at.id)}${selector && " > " + selector}`)) {
      return { selector: `#${CSS.escape(at.id)}${selector && " > " + selector}` };
    }
    const same = Array.from(at.parentNode?.children ?? []).filter((it) => it.localName === at.localName);
    const place = same.length > 1 ? `:nth-of-type(${same.indexOf(at) + 1})` : "";
    selector = name + place + (selector && " > " + selector);
    if (isOnly(selector)) break;
  }
  return { selector };
};

const quad = (left, top, right, bottom) => [left, top, right, top, right, bottom, left, bottom];

methods["DOM.getBoxModel"] = (params) => {
  const element = nodeOf(params);
  if (element.nodeType !== Node.ELEMENT_NODE || !element.getClientRects().length) {
    throw new Error("Could not compute box model.");
  }
  const { left, top, right, bottom, width, height } = element.getBoundingClientRect();
  const style = getComputedStyle(element);
  const sides = (name) =>
    ["left", "top", "right", "bottom"].map((side) => parseFloat(style.getPropertyValue(name.replace("*", side))) || 0);
  const grow = ([l, t, r, b], [dl, dt, dr, db], by) => [l + dl * by, t + dt * by, r - dr * by, b - db * by];
  const border = [left, top, right, bottom];
  const padding = grow(border, sides("border-*-width"), 1);
  const content = grow(padding, sides("padding-*"), 1);
  const margin = grow(border, sides("margin-*"), -1);
  return {
    model: {
      content: quad(...content),
      padding: quad(...padding),
      border: quad(...border),
      margin: quad(...margin),
      width: Math.round(width * 100) / 100,
      height: Math.round(height * 100) / 100,
    },
  };
};

/** Ours: what a node listens for. */
methods["DOM.getListenerTypes"] = (params) => {
  const listeners = [];
  for (let node = nodeOf(params); node; node = outerOf(node)) {
    const types = engine("listeners", node) ?? [];
    for (const text of types) {
      listeners.push({
        nodeId: idOf(node),
        nodeName: node.nodeName.toLowerCase(),
        type: text.slice(1),
        useCapture: text[0] === "c",
      });
    }
  }
  for (const text of engine("listeners", window) ?? []) {
    listeners.push({ nodeName: "window", type: text.slice(1), useCapture: text[0] === "c" });
  }
  return { listeners };
};

methods["Overlay.highlightNode"] = (params) => void engine("highlight", nodeOf(params));
methods["Overlay.hideHighlight"] = () => void engine("highlight");
