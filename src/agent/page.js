// Reads and uses a page for an agent. Runs in a world of its own in every document, where the page's
// scripts can neither see nor change it. The browser asks through the answers to `host`.
"use strict";
(() => {
  // These stay where they are, as this can run again in the same world. See `Pages::new`.
  const host = globalThis.__sanderlingHost;
  /** Which frame an `<iframe>` holds, or without one, which frame this is. */
  const frameOf = globalThis.__sanderlingFrame;
  /** What the page has started: when its next timer is due, how much it has asked for, how much of that is still to come, and how often it went elsewhere. */
  const busy = () => {
    const [due, asked, running, departures] = globalThis.__sanderlingBusy().split(" ").map(Number);
    return { due: due < 0 ? Infinity : due, asked, running, departures };
  };

  const shown = globalThis.__sanderlingShown;

  const LONGEST_LABEL = 160;
  const LONGEST_VALUE = 200;
  const MOST_OPTIONS = 15;
  /** How much later than it should a timer of the page may run, in milliseconds. */
  const LATEST_TIMER = 500;
  /** The smallest frame that is worth reading. Smaller ones only measure. */
  const SMALLEST_FRAME = 50;
  /** In front of the name of a frame, where its text belongs. The browser puts it in. No other text has this character. */
  const MARK = "\u0000";
  /** Stands for `](` behind the name of a control until its line is done, as pages can write that too. */
  const NUMBER = "\u0001";

  const SKIPPED = new Set([
    "SCRIPT", "STYLE", "NOSCRIPT", "TEMPLATE", "HEAD", "LINK", "META", "OBJECT", "EMBED", "AUDIO", "DATALIST",
  ]);
  /** What most pages have around what they are about. */
  const AROUND = new Set(["NAV", "FOOTER", "ASIDE"]);
  const ROLES_AROUND = new Set(["navigation", "contentinfo", "complementary", "banner"]);
  const CLICKABLE_ROLES = new Set([
    "button", "link", "checkbox", "radio", "tab", "switch", "option", "menuitem", "menuitemcheckbox",
    "menuitemradio", "treeitem", "combobox", "slider", "spinbutton",
  ]);
  const TEXT_ROLES = new Set(["textbox", "searchbox"]);
  const BUTTON_TYPES = new Set(["button", "submit", "reset", "image"]);
  /** What these hold is chosen, and not typed. */
  const PICKED_TYPES = new Set(["color", "date", "datetime-local", "month", "range", "time", "week"]);
  const CONTROLS = "a[href], button, input, select, textarea, summary, [role], [contenteditable]";

  // Elements and their numbers

  const numbers = new WeakMap();
  const elements = new Map();
  let next = 1;

  function number(element) {
    let found = numbers.get(element);
    if (!found) {
      found = next++;
      numbers.set(element, found);
      elements.set(found, new WeakRef(element));
    }
    return found;
  }

  function find(ref) {
    const element = elements.get(ref)?.deref();
    return element?.isConnected ? element : null;
  }

  // Text

  const clean = (text) => String(text ?? "").replace(/[\u0000-\u0008\u000b-\u001f\u007f\u200b\u2060\ufeff\u{e0000}-\u{e007f}]/gu, "");
  const squeeze = (text) => clean(text).replace(/\s+/g, " ").trim();
  const shorten = (text, limit) => (text.length > limit ? text.slice(0, limit - 1) + "…" : text);
  const quote = (text) => `"${shorten(squeeze(text), LONGEST_VALUE).replaceAll('"', "'")}"`;

  // What a person would see

  function parseColor(text) {
    const parts = /^rgba?\(([^)]+)\)$/.exec(text)?.[1].split(/[\s,/]+/).filter(Boolean).map(parseFloat);
    return parts && { red: parts[0], green: parts[1], blue: parts[2], alpha: parts[3] ?? 1 };
  }

  /** The styles that were asked for, by the texts of `shown`. Most elements look like many others. */
  const styles = new Map();

  function styleOf(element) {
    const text = shown(element);
    let style = styles.get(text);
    if (!style) {
      const [display, opacity, visibility, position, overflow, clip, spaces, cursor, size, backgroundClip, color, background, picture] = text.split("\n");
      style = {
        display: display || "none",
        opacity: parseFloat(opacity),
        isVisible: visibility === "visible",
        isPlaced: position === "absolute" || position === "fixed",
        canOverflow: overflow === "visible",
        isClipped: /^rect\((0|1)px,? (0|1)px,? (0|1)px,? (0|1)px\)$/.test(clip),
        isPreformatted: spaces === "preserve",
        isPointer: cursor === "pointer",
        size: parseFloat(size),
        isCutToText: backgroundClip === "text",
        color: parseColor(color),
        background: parseColor(background),
        hasPicture: picture === "picture",
      };
      if (styles.size > 1000) styles.clear();
      styles.set(text, style);
    }
    return style;
  }

  const isSame = (one, other) =>
    Math.abs(one.red - other.red) + Math.abs(one.green - other.green) + Math.abs(one.blue - other.blue) < 18;

  /** Whether something that is not a plain colour may lie behind the element. */
  function hasPictureBehind(element) {
    const box = element.getBoundingClientRect();
    let around = element;
    for (let level = 0; level < 6 && around.parentElement; level++) {
      around = around.parentElement;
      for (const other of around.querySelectorAll("img, video, canvas, svg, picture, [style*=background]")) {
        if (other === element || other.contains(element)) continue;
        const place = other.getBoundingClientRect();
        if (place.left < box.right && place.right > box.left && place.top < box.bottom && place.bottom > box.top) return true;
      }
    }
    if (box.top >= 0 && box.bottom <= innerHeight && box.left >= 0 && box.right <= innerWidth) {
      for (const other of document.elementsFromPoint((box.left + box.right) / 2, (box.top + box.bottom) / 2)) {
        if (other.contains(element)) continue;
        const style = styleOf(other);
        if (style.hasPicture || (style.background?.alpha ?? 0) > 0.1) return true;
      }
    }
    return false;
  }

  /** Whether an element is there for programs only: a pixel in size, or beside the page. */
  function isTuckedAway(element, style) {
    const { isPlaced, canOverflow } = style;
    if (!isPlaced && canOverflow) return false;
    const box = element.getBoundingClientRect();
    if (!canOverflow && box.width <= 1 && box.height <= 1 && element.firstChild) return true;
    if (!isPlaced || (box.width === 0 && box.height === 0)) return false;
    if (style.isClipped) return true;
    return box.right + scrollX <= 0 || box.bottom + scrollY <= 0;
  }

  // Reading

  const roleOf = (element) => element.getAttribute("role")?.trim().split(/\s+/)[0].toLowerCase() ?? "";
  const isEditable = (element) =>
    /^(|true|plaintext-only)$/i.test(element.getAttribute("contenteditable") ?? "no");

  /** The words of a label around a list, without the choices of that list. */
  const textOfLabel = (label) =>
    [...label.querySelectorAll("select")].reduce((text, list) => text.replace(list.innerText, () => " "), label.innerText);

  function label(element) {
    const byId = (element.getAttribute("aria-labelledby") ?? "").split(/\s+/).filter(Boolean)
      .map((id) => element.getRootNode().getElementById?.(id)?.textContent ?? "").join(" ");
    const labels = element.labels ? [...element.labels].map(textOfLabel).join(" ") : "";
    const picture = element.querySelector("img[alt]:not([alt='']), svg title, [aria-label], [title]");
    for (const text of [
      byId, element.getAttribute("aria-label"), labels, element.getAttribute("placeholder"), element.getAttribute("title"),
      picture?.getAttribute("alt") ?? picture?.getAttribute("aria-label") ?? picture?.getAttribute("title") ?? picture?.textContent,
      element.getAttribute("name"),
    ]) {
      const squeezed = squeeze(text);
      if (squeezed) return shorten(squeezed, LONGEST_LABEL);
    }
    return "";
  }

  function states(element) {
    const found = [];
    const says = (name) => element.getAttribute(`aria-${name}`) === "true";
    if (element.checked || says("checked")) found.push("checked");
    if (says("selected")) found.push("selected");
    if (says("pressed")) found.push("pressed");
    if (element.disabled || says("disabled")) found.push("disabled");
    if (element.required) found.push("required");
    if (element.readOnly) found.push("read only");
    if (element.hasAttribute("aria-expanded")) found.push(says("expanded") ? "open" : "closed");
    if (element.willValidate && element.value && !element.validity.valid) found.push("not valid");
    return found.map((state) => `, ${state}`).join("");
  }

  function describeInput(element) {
    const type = element.localName === "textarea" ? "text" : element.type;
    const name = label(element);
    if (type === "checkbox" || type === "radio") return `${type} ${quote(name)}`;
    if (type === "file") return `file ${quote(name)}`;
    const kind = type === "text" || type === "search" || type === "email" || type === "tel" || type === "url" ? "text field" : `${type} field`;
    let value = element.value;
    if (type === "password") value = value && "•••";
    return `${kind} ${quote(name)}${value ? ` = ${quote(value)}` : ""}`;
  }

  function describeSelect(element) {
    const options = [...element.options].filter((option) => !option.disabled || option.selected);
    const names = options.slice(0, MOST_OPTIONS).map((option) => shorten(squeeze(option.label || option.text), 40));
    const more = options.length > MOST_OPTIONS ? ` | … ${options.length - MOST_OPTIONS} more` : "";
    const chosen = [...element.selectedOptions].map((option) => option.label || option.text).join(", ");
    return `choice ${quote(label(element))} = ${quote(chosen)} of ${names.join(" | ")}${more}`;
  }

  function read({ links }) {
    const main = [];
    const around = [];
    const controls = [];
    let lines = main;
    let line = "";
    let prefix = "";
    let hidden = 0;

    /** Leaves only real controls with a number. */
    const finish = (text) => text.replace(/\]\((?=\s*\d+\s*\))/g, "] (").replaceAll(NUMBER, "](");

    function end() {
      const text = line.replace(/[ \t]+/g, " ").trim();
      if (text) {
        const full = prefix + finish(text);
        // Pages often have the same text twice in a row, for wide and narrow windows.
        if (lines.at(-1) !== full || text.length < 20) lines.push(full);
        prefix = "";
      }
      line = "";
    }

    /** The text of a control, in one piece. */
    function inside(element, context) {
      const before = [lines, line, prefix];
      [lines, line, prefix] = [[], "", ""];
      children(element, { ...context, inControl: true });
      end();
      const text = squeeze(lines.join(" "));
      [lines, line, prefix] = before;
      return shorten(text, LONGEST_LABEL * 2);
    }

    function children(element, context) {
      const inner = element.shadowRoot ?? element;
      const nodes = element.localName === "slot" && element.assignedNodes().length ? element.assignedNodes() : inner.childNodes;
      for (const node of nodes) {
        if (node.nodeType === Node.TEXT_NODE) text(node, context);
        else if (node.nodeType === Node.ELEMENT_NODE) visit(node, context);
      }
    }

    function text(node, context) {
      const content = clean(node.data);
      if (!content.trim()) {
        if (line && content) line += " ";
        return;
      }
      if (context.isHidden || context.isLabel) return;
      if (context.isUnseen === undefined) {
        const { style, background, element } = context;
        const { color } = style;
        context.isUnseen = style.size < 3 || (color && !style.isCutToText &&
          (color.alpha < 0.08 || (background && isSame(color, background) && !hasPictureBehind(element))));
      }
      if (context.isUnseen) {
        hidden++;
        return;
      }
      if (context.isPreformatted) {
        const parts = content.split("\n");
        parts.forEach((part, index) => {
          if (index) {
            if (line.trim()) lines.push(prefix + finish(line.trimEnd()));
            line = "";
          }
          line += part;
        });
      } else {
        line += content.replace(/\s+/g, " ");
      }
    }

    function put(description, element) {
      controls.push([description, element]);
      line += `${line && !/\s$/.test(line) ? " " : ""}[${description}${NUMBER}${number(element)}) `;
    }

    function visit(element, parent) {
      const tag = element.tagName.toUpperCase();
      if (SKIPPED.has(tag)) return;
      if (tag === "BR") {
        if (parent.inControl) line += " ";
        else end();
        return;
      }
      // The text of a PDF file lies transparent over the picture of its page, and says what comes after
      // each piece. Only our own viewer has this type.
      if (element.dataset?.end !== undefined && document.contentType === "application/pdf") {
        line += clean(element.textContent).replace(/\s+/g, " ");
        if (element.dataset.end.includes("\n")) end();
        else line += element.dataset.end;
        return;
      }
      const style = styleOf(element);
      // Pages of a PDF file that are far away have their text, but do not show it.
      if (style.display === "none" && !(element.className === "over" && document.contentType === "application/pdf")) return;
      const isInput = tag === "INPUT";
      if (style.opacity < 0.05 && !isInput) {
        if (element.textContent.trim()) hidden++;
        return;
      }
      if (!isInput && isTuckedAway(element, style)) {
        return;
      }
      const isHidden = !style.isVisible;
      const own = style.background;
      const background = style.hasPicture ? null
        : own?.alpha > 0.9 ? own
        : own?.alpha > 0.05 || style.isPlaced ? null
        : parent.background;
      const context = {
        style, background, element, isHidden,
        inControl: parent.inControl,
        inCell: parent.inCell,
        isLabel: parent.isLabel,
        isPointer: style.isPointer,
        isPreformatted: style.isPreformatted && tag !== "TEXTAREA",
      };
      const role = roleOf(element);

      const isAround = !parent.inControl && lines === main &&
        (AROUND.has(tag) || ROLES_AROUND.has(role) || (tag === "HEADER" && !element.closest("main, article, section")));
      if (isAround) {
        end();
        lines = around;
      }
      visible(element, tag, role, style, context, parent);
      if (isAround) {
        end();
        lines = main;
      }
    }

    function visible(element, tag, role, style, context, parent) {
      if (!context.isHidden) {
        if (tag === "INPUT" && element.type !== "hidden" && !BUTTON_TYPES.has(element.type)) {
          return put(describeInput(element) + states(element), element);
        }
        if (tag === "TEXTAREA") return put(describeInput(element) + states(element), element);
        if (tag === "SELECT") return put(describeSelect(element) + states(element), element);
        if (isEditable(element) || TEXT_ROLES.has(role)) {
          const value = squeeze(element.innerText);
          return put(`text field ${quote(label(element))}${value ? ` = ${quote(value)}` : ""}`, element);
        }
        if (tag === "INPUT") {
          if (element.type === "hidden") return;
          return put(`button ${shorten(squeeze(element.value), LONGEST_LABEL) || label(element) || element.type}${states(element)}`, element);
        }
        if (tag === "LABEL" && element.control && !parent.inControl) {
          const type = element.control.type;
          if (element.control.getClientRects().length) {
            // The control says it too.
            context.isLabel = true;
          } else if (type === "checkbox" || type === "radio") {
            // The page draws its own.
            return put(`${type} ${quote(element.innerText)}${states(element.control)}`, element);
          }
        }
        if (tag === "IMG") {
          const alt = squeeze(element.alt);
          if (alt && element.width >= 24) line += parent.inControl ? ` ${shorten(alt, LONGEST_LABEL)} ` : ` (image: ${shorten(alt, LONGEST_LABEL)}) `;
          return;
        }
        if (tag === "SVG" || tag === "CANVAS" || tag === "VIDEO") {
          if (parent.inControl) return;
          const name = squeeze(element.getAttribute("aria-label"));
          const kind = tag === "SVG" ? "drawing" : tag.toLowerCase();
          if (name || (tag !== "SVG" && element.clientWidth >= SMALLEST_FRAME)) line += ` (${kind}${name && `: ${shorten(name, LONGEST_LABEL)}`}) `;
          return;
        }
        if (tag === "IFRAME" || tag === "FRAME") {
          if (element.clientWidth >= SMALLEST_FRAME && element.clientHeight >= SMALLEST_FRAME && !parent.inControl) {
            const name = frameOf(element);
            if (name) {
              end();
              lines.push(MARK + name);
            }
          }
          return;
        }
        const isLink = tag === "A" && element.hasAttribute("href");
        const isNative = isLink || tag === "BUTTON" || tag === "SUMMARY";
        const isControl = isNative || CLICKABLE_ROLES.has(role) || element.hasAttribute("onclick") ||
          (context.isPointer && !parent.isPointer && tag !== "LABEL" && tag !== "BODY");
        if (isControl && !parent.inControl) {
          const holdsOthers = [...element.querySelectorAll(CONTROLS)].some((other) =>
            /^(A|BUTTON|INPUT|SELECT|TEXTAREA|SUMMARY)$/i.test(other.tagName) || CLICKABLE_ROLES.has(roleOf(other)) || isEditable(other));
          if (!holdsOthers) {
            const kind = isLink || role === "link" ? "" : role && role !== "button" ? `${role} ` : isNative || role === "button" ? "button " : "";
            const name = inside(element, context) || label(element);
            if (name || isNative) {
              const heading = /^H[1-6]$/.test(tag) ? null : element.querySelector("h1, h2, h3");
              const isBlock = !/^(inline|contents)/.test(style.display) || heading;
              if (isBlock && (isLink || !isNative) && !kind) end();
              let target = "";
              if (isLink && (links || !name)) target = ` → ${shorten(element.href, 300)}`;
              put(`${kind}${name}${states(element)}${target}`, element);
              if (isBlock && (isLink || !isNative) && !kind) end();
            }
            return;
          }
          if (isNative) put("open", element);
        }
      }

      if (parent.inControl) {
        const isInline = /^(inline|contents)/.test(style.display);
        if (!isInline) line += " ";
        children(element, context);
        if (!isInline) line += " ";
        return;
      }
      if (tag === "DETAILS" && !element.open) {
        const summary = element.querySelector("summary");
        if (summary) visit(summary, context);
        return end();
      }
      const heading = /^H([1-6])$/.exec(tag)?.[1] ?? (role === "heading" ? element.getAttribute("aria-level") || "2" : null);
      if (heading) {
        end();
        prefix = "#".repeat(Math.min(6, heading)) + " ";
        children(element, context);
        end();
        prefix = "";
        return;
      }
      if (tag === "TD" || tag === "TH" || style.display === "table-cell") {
        if (line.trim()) line = `${line.trimEnd()} | `;
        // A cell stays on the line of its row, unless there is much in it.
        context.inCell = !element.querySelector("table, ul, ol, p + p, iframe, h1, h2, h3");
        children(element, context);
        return;
      }
      if (tag === "HR") {
        end();
        return;
      }
      if (/^(inline|contents)$/.test(style.display)) return children(element, context);
      if (style.display === "inline-block" || (parent.inCell && style.display !== "table-row")) {
        if (line && !/\s$/.test(line)) line += " ";
        children(element, context);
        if (line && !/\s$/.test(line)) line += " ";
        return;
      }
      end();
      if (tag === "LI" || role === "listitem") prefix = "- ";
      children(element, context);
      end();
      if (tag === "LI" || role === "listitem") prefix = "";
    }

    if (document.body) {
      const root = styleOf(document.documentElement).background;
      visit(document.body, {
        background: root?.alpha > 0.9 ? root : { red: 255, green: 255, blue: 255, alpha: 1 },
        isPointer: styleOf(document.body).isPointer,
      });
      end();
    }
    const open = [...document.querySelectorAll("dialog[open], [role=dialog], [role=alertdialog]")]
      .filter((dialog) => dialog.getClientRects().length && styleOf(dialog).isVisible).length;
    return {
      title: shorten(squeeze(document.title), 200), url: location.href,
      main, around, hidden, open, controls,
      scrolled: Math.round(scrollY), height: Math.round(document.documentElement?.scrollHeight ?? 0), window: innerHeight,
    };
  }

  // Frames

  function framesIn(root) {
    const found = [];
    for (const element of root.querySelectorAll("*")) {
      if (/^I?FRAME$/i.test(element.tagName)) found.push(element);
      if (element.shadowRoot) found.push(...framesIn(element.shadowRoot));
    }
    return found;
  }

  /**
   * The controls with a name, as `read` shows them: those with just that name, and those that have it
   * in theirs. `isField` is for looking for something to fill in.
   */
  function look({ name, isField }) {
    const simple = (text) => squeeze(text).toLowerCase().replaceAll('"', "'");
    const wanted = simple(name);
    const same = [];
    const similar = [];
    const known = new Set();
    for (const [description, element] of read({}).controls) {
      if (known.has(element)) continue;
      known.add(element);
      const role = roleOf(element);
      const isText = isEditable(element) || TEXT_ROLES.has(role) || element.localName === "textarea" ||
        (element.localName === "input" && !BUTTON_TYPES.has(element.type) && !/^(checkbox|radio)$/.test(element.type));
      const canFill = isText || element.localName === "select" || element.localName === "label" ||
        /^(checkbox|radio)$/.test(element.type) || /^(checkbox|radio|switch|combobox)$/.test(role);
      if (isField && !canFill) continue;
      const quoted = /^[a-z -]+ "([^"]*)"/.exec(description)?.[1];
      const plain = description.replace(/(, (checked|selected|pressed|disabled|required|read only|open|closed|not valid))+$/, "");
      const names = [description, plain, quoted ?? plain.replace(/^button /, ""), role && plain.replace(`${role} `, "")].map(simple);
      const found = {
        ref: number(element),
        text: `[${shorten(description, LONGEST_LABEL)}](${number(element)})`,
        // A field and its button often have the same name.
        rank: !isField && isText ? 1 : 0,
        leads: element.localName === "a" ? element.href : "",
      };
      if (names.includes(wanted)) same.push(found);
      else if (wanted && simple(quoted ?? plain).includes(wanted)) similar.push(found);
    }
    return { same: same.slice(0, 20), similar: similar.slice(0, 20) };
  }

  // Acting

  const sleep = (time) => new Promise((resolve) => setTimeout(resolve, time));

  /** Waits until a change has been drawn. */
  const drawn = (longest = 500) => new Promise((resolve) => {
    const limit = setTimeout(resolve, longest);
    requestAnimationFrame(() => requestAnimationFrame(() => {
      clearTimeout(limit);
      resolve();
    }));
  });

  function deepest(x, y) {
    let found = document.elementFromPoint(x, y);
    while (found?.shadowRoot) {
      const inner = found.shadowRoot.elementFromPoint(x, y);
      if (!inner || inner === found) break;
      found = inner;
    }
    return found;
  }

  function isWithin(inner, outer) {
    for (let node = inner; node; node = node.parentNode ?? node.host) if (node === outer) return true;
    return false;
  }

  const describe = (element) => {
    const text = squeeze(element.innerText) || label(element);
    return `<${element.localName}>${text ? ` ${quote(shorten(text, 60))}` : ""}`;
  };

  const GONE = { error: "There is no such element any more. Read the page again for new numbers." };

  /** Brings an element into view and says where to click on it. */
  async function point({ ref }) {
    const end = performance.now() + 2000;
    for (;;) {
      const found = await tryPoint(ref);
      // A page that is not drawn yet has nothing anywhere.
      if (!found.isNowhere || performance.now() > end) return found;
      await sleep(30);
    }
  }

  async function tryPoint(ref) {
    let element = find(ref);
    if (!element) return GONE;
    if (element.disabled) return { error: "This control is disabled." };
    if (element.localName === "option") element = element.closest("select") ?? element;
    const shows = (one) => {
      const box = one.getBoundingClientRect();
      return box.width > 1 && box.height > 1 && getComputedStyle(one).opacity !== "0";
    };
    // Many pages draw their own checkbox and hide the real one.
    if (!shows(element) && element.labels?.length) element = [...element.labels].find(shows) ?? element;
    const before = element.getBoundingClientRect();
    if (before.top < 0 || before.left < 0 || before.bottom > innerHeight || before.right > innerWidth) {
      element.scrollIntoView({ block: "center", inline: "nearest", behavior: "instant" });
    }
    await drawn();
    const boxes = [...element.getClientRects()].filter((box) => box.width > 0 && box.height > 0);
    if (!boxes.length) {
      element.click();
      return { done: true };
    }
    let cover = null;
    for (const box of boxes.slice(0, 3)) {
      const left = Math.max(box.left, 0), right = Math.min(box.right, innerWidth);
      const top = Math.max(box.top, 0), bottom = Math.min(box.bottom, innerHeight);
      if (left >= right || top >= bottom) continue;
      for (const [across, down] of [[0.5, 0.5], [0.15, 0.5], [0.85, 0.5], [0.5, 0.15], [0.5, 0.85]]) {
        const x = left + (right - left) * across;
        const y = top + (bottom - top) * down;
        const hit = deepest(x, y);
        if (hit && (isWithin(hit, element) || [...(element.labels ?? [])].some((label) => isWithin(hit, label)))) return { x, y };
        cover ??= hit;
      }
    }
    return cover
      ? { error: "Something else covers this element. Close that first. It is:", about: describe(cover) }
      : { error: "This element is not in view and cannot be scrolled to.", isNowhere: true };
  }

  /** Where a frame's page starts in this one. */
  async function frame({ name }) {
    const element = framesIn(document).find((element) => frameOf(element) === name);
    if (!element) return GONE;
    const box = element.getBoundingClientRect();
    if (box.top < 0 || box.bottom > innerHeight) {
      element.scrollIntoView({ block: "nearest", behavior: "instant" });
      await drawn();
    }
    const now = element.getBoundingClientRect();
    const style = getComputedStyle(element);
    return {
      x: now.left + element.clientLeft + parseFloat(style.paddingLeft),
      y: now.top + element.clientTop + parseFloat(style.paddingTop),
    };
  }

  function tell(element) {
    element.dispatchEvent(new Event("input", { bubbles: true, composed: true }));
    element.dispatchEvent(new Event("change", { bubbles: true }));
  }

  /** Sets what can be set at once. Answers with `type` for what has to be typed. */
  function set({ ref, value }) {
    const element = find(ref);
    if (!element) return GONE;
    if (element.disabled || element.readOnly) return { error: "This field cannot be changed." };
    const wanted = squeeze(String(value));
    const role = roleOf(element);
    if (element.localName === "select") {
      const names = element.multiple && Array.isArray(value) ? value.map(squeeze) : [wanted];
      const options = [...element.options];
      const chosen = names.map((name) => {
        const small = name.toLowerCase();
        const text = (option) => squeeze(option.label || option.text).toLowerCase();
        return options.find((option) => text(option) === small) ?? options.find((option) => option.value === name) ??
          options.find((option) => text(option).includes(small));
      });
      if (chosen.includes(undefined)) {
        return { error: "There is no such option. There are:", about: options.slice(0, 100).map((option) => squeeze(option.label || option.text)).join(" | ") };
      }
      for (const option of options) if (element.multiple) option.selected = chosen.includes(option);
      if (!element.multiple) element.selectedIndex = options.indexOf(chosen[0]);
      tell(element);
      return { done: true };
    }
    if (element.type === "checkbox" || element.type === "radio" || ["checkbox", "switch", "radio"].includes(role)) {
      const isOn = element.checked ?? element.getAttribute("aria-checked") === "true";
      const shouldBeOn = value === true || /^(true|on|yes|1|checked)$/i.test(wanted);
      return isOn === shouldBeOn ? { done: true } : { click: true };
    }
    if (element.type === "file") return { error: "Files cannot be uploaded." };
    if (PICKED_TYPES.has(element.type)) {
      element.focus();
      element.value = wanted;
      tell(element);
      if (element.value !== wanted) return { error: `This ${element.type} field does not take ${quote(wanted)}. It holds this now:`, about: quote(element.value) };
      return { done: true };
    }
    const isField = element.localName === "textarea" || element.localName === "input" || element.isContentEditable || TEXT_ROLES.has(role) || role === "combobox";
    return isField ? { type: true, isRich: !("value" in element) } : { error: "This is not a field. Use `click` for it." };
  }

  /** Selects what a field holds, so that typing takes its place. Answers with whether there is anything. */
  function selectAll({ ref }) {
    const element = find(ref);
    if (!element) return GONE;
    let hasMoved = false;
    let focused = document.activeElement;
    while (focused?.shadowRoot?.activeElement) focused = focused.shadowRoot.activeElement;
    if (!focused || focused === document.body) {
      element.focus();
      focused = element;
      hasMoved = true;
    }
    if (typeof focused.select === "function" && "value" in focused) {
      focused.select();
      return { hasMoved, holds: focused.value.length > 0 };
    }
    getSelection().selectAllChildren(focused);
    return { hasMoved, holds: squeeze(focused.innerText).length > 0 };
  }

  function holds({ ref }) {
    const element = find(ref);
    if (!element) return GONE;
    return { value: element.type === "password" ? null : clean(element.value ?? element.innerText) };
  }

  function scroll({ to, ref }) {
    let element = ref ? find(ref) : null;
    if (ref && !element) return GONE;
    const canScroll = (one) => one.scrollHeight > one.clientHeight + 4 && /auto|scroll/.test(getComputedStyle(one).overflowY);
    while (element && !canScroll(element)) element = element.parentElement;
    const root = document.scrollingElement ?? document.documentElement;
    if (!element && root.scrollHeight <= innerHeight + 4) {
      // Apps often scroll a part of the page instead.
      const parts = [...document.querySelectorAll("*")].filter((one) => one.clientHeight > innerHeight / 3 && canScroll(one));
      element = parts.sort((one, other) => other.clientHeight * other.clientWidth - one.clientHeight * one.clientWidth)[0];
    }
    element ??= root;
    const before = element.scrollTop;
    const page = (element === root ? innerHeight : element.clientHeight) * 0.9;
    const top = { down: before + page, up: before - page, top: 0, bottom: element.scrollHeight }[to];
    element.scrollTo({ top, behavior: "instant" });
    return { moved: Math.round(element.scrollTop - before), at: Math.round(element.scrollTop), height: element.scrollHeight };
  }

  /** Whether the page has nothing to show yet, as when a script is still to build it. */
  const isEmpty = () =>
    !document.querySelector("img, canvas, video, svg, input, button, iframe") &&
    ![...document.querySelectorAll("h1, p, a, li")].slice(0, 20).some((element) => element.innerText.trim()) &&
    !squeeze(document.body?.innerText);

  /** What `busy` said when somebody last waited for it. */
  let known = busy();

  /**
   * Waits until the page is done with what it does. `time` is for a page that has started nothing:
   * it is done when nothing changes for so long. `timers` is how far ahead one of its timers counts.
   * Answers at once when it goes elsewhere, and soon when it has asked for something, as the browser
   * knows more about that.
   */
  async function quiet({ time, timers, limit }) {
    const start = performance.now();
    const end = start + limit;
    while (document.readyState === "loading") {
      if (performance.now() > end) return {};
      await sleep(4);
    }
    let changed = performance.now();
    const observer = new MutationObserver(() => (changed = performance.now()));
    observer.observe(document, { childList: true, subtree: true, characterData: true });
    try {
      for (;;) {
        // Short, but a turn for everything that the page has waiting.
        await sleep(4);
        const before = known;
        known = busy();
        if (known.departures !== before.departures) return { isLeaving: true };
        const now = performance.now();
        if (known.asked !== before.asked || known.running !== before.running) changed = now;
        if (now >= end) return known.running ? {} : { isQuiet: false };
        if (known.running) continue;
        // One timer often starts the next one, for as long as the page is open. One that should have
        // run already is only late, as on a busy machine.
        const isDue = known.due <= timers && now - start < timers + (known.due > 0 ? time : LATEST_TIMER);
        if (now - changed < time || isDue) continue;
        // What a click has changed, such as a style, may show only in the next pictures.
        await drawn(500);
        if (changed > now) continue;
        const { asked, running, departures } = busy();
        if (asked === known.asked && !running && departures === known.departures) return { isQuiet: true, isEmpty: isEmpty() };
      }
    } finally {
      observer.disconnect();
    }
  }

  const commands = {
    read: (options) => ({ ...read(options), controls: undefined }), look,
    drawn: () => drawn().then(() => ({})), point, frame, set, selectAll, holds, scroll, quiet,
    where: () => ({ name: frameOf(), inside: framesIn(document).map((element) => frameOf(element)).filter(Boolean) }),
    contains: ({ text }) => ({ found: squeeze(document.body?.innerText).toLowerCase().includes(squeeze(text).toLowerCase()) }),
  };

  async function run(message) {
    const { command, next: from, ...options } = JSON.parse(message);
    if (from) next = Math.max(next, from);
    let value;
    try {
      value = await commands[command](options);
    } catch (error) {
      value = { error: "The page could not be used:", about: clean(error?.message ?? error) };
    }
    return { value, next };
  }

  async function serve() {
    let message = { isFirst: true };
    for (;;) {
      let request;
      try {
        request = await host(JSON.stringify(message));
      } catch {
        return;
      }
      const { id } = JSON.parse(request);
      if (JSON.parse(request).command === "quiet") {
        // Others can come during this one.
        run(request).then((answer) => host(JSON.stringify({ id, ...answer, isLate: true })).catch(() => {}));
        message = { ready: true };
      } else {
        message = { id, ...(await run(request)) };
      }
    }
  }
  serve();
})();
