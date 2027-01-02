// Shows a PDF file. Runs in viewer.html as `(code)(file, disposition, length)`. `file` is a PdfFile,
// see PdfFile.webidl. Everything from the file goes into the page as text, never as HTML.
((file, disposition, length) => {
  "use strict";
  const GAP = 12, TOP = 60, BAR = 48;
  const ZOOMS = [0.1, 0.25, 0.33, 0.5, 0.67, 0.75, 0.9, 1, 1.1, 1.25, 1.5, 1.75, 2, 2.5, 3, 4, 5, 6, 8];
  // A picture of a page has at most this many pixels. What is larger on the screen gets a second one,
  // of the part that shows.
  const MOST_PIXELS = 12e6, LONGEST_SIDE = 8000;
  // Pages around those that show which keep their pictures.
  const KEPT = 2;
  // The text of this many pages is there for finding it, also if nobody has looked at them yet.
  const MOST_READ = 1500;

  const get = (id) => document.getElementById(id);
  const main = document.querySelector("main");
  const create = (name, properties) => Object.assign(document.createElement(name), properties);

  const nameOf = () => {
    const said = /filename\*\s*=\s*utf-8'[^']*'([^;]+)/i.exec(disposition) ?? /filename\s*=\s*(?:"([^"]+)"|([^;]+))/i.exec(disposition);
    const last = (said?.[1] ?? said?.[2] ?? location.pathname.split("/").pop() ?? "").trim();
    let name = last;
    try {
      name = decodeURIComponent(last);
    } catch {
      // As it is.
    }
    if (!name || location.protocol === "blob:" || location.protocol === "data:") name = said ? name : "document";
    // Without signs that turn the direction of the text, which hide what a name ends with.
    name = name.replace(/[\u061c\u200e\u200f\u202a-\u202e\u2066-\u2069]/g, "");
    return /\.pdf$/i.test(name) ? name : `${name}.pdf`;
  };
  const name = nameOf();
  document.title = name;
  get("name").textContent = name;

  // Each has: width, height (of the page at 100 %), element, top, whole, part, text
  let pages = [];
  let turns = 0;
  let zoom = 1, isFitted = true;
  let isBusy = false;

  const sizeOf = (page) => (turns % 2 ? [page.height, page.width] : [page.width, page.height]);

  // ---- Where things are. All of this is calculated, so that the page is never laid out for it.

  // For what was placed on the page as it is when it is not turned. `unit` is of CSS.
  const turned = ({ width, height }, unit = (length) => `${length}px`) =>
    ["", `translate(${unit(height)}, 0px) rotate(90deg)`, `translate(${unit(width)}, ${unit(height)}) rotate(180deg)`, `translate(0px, ${unit(width)}) rotate(270deg)`][turns];
  const fitted = () => {
    const widest = Math.max(...pages.slice(0, 200).map((page) => sizeOf(page)[0]));
    return Math.min(Math.max((document.documentElement.clientWidth - 2 * GAP) / widest, 0.1), innerWidth < 700 ? 2 : 1.5);
  };
  const place = () => {
    let top = TOP;
    for (const page of pages) {
      const [width, height] = sizeOf(page).map((side) => Math.max(Math.round(side * zoom), 1));
      page.top = top;
      if (page.shownWidth !== width || page.shownHeight !== height) {
        page.shownWidth = width;
        page.shownHeight = height;
        page.element.style.width = `${width}px`;
        page.element.style.height = `${height}px`;
      }
      if (page.over) page.over.style.transform = `scale(${zoom})`;
      if (page.form) page.form.style.transform = `scale(${zoom}) ${turned(page)}`;
      top += height + GAP;
    }
  };
  // The page at this height of the document.
  const pageAt = (y) => {
    let low = 0, high = pages.length - 1;
    while (low < high) {
      const middle = (low + high + 1) >> 1;
      if (pages[middle].top <= y) low = middle;
      else high = middle - 1;
    }
    return low;
  };
  const shown = () => [pageAt(scrollY + BAR), pageAt(scrollY + innerHeight)];
  // The text of these pages has no boxes, which would take far more memory than the text itself.
  const isFar = (index, [first, last]) => index < first - KEPT || index > last + KEPT;
  const current = () => pageAt(scrollY + BAR + (innerHeight - BAR) * 0.4);

  const go = (index, y = 0) => {
    const page = pages[Math.min(Math.max(index, 0), pages.length - 1)];
    if (page) scrollTo({ top: page.top + y * zoom - BAR - (y ? 20 : 8), behavior: "instant" });
  };
  // Changes the size of the pages around a point of the window that stays where it is.
  const change = (action, y = BAR) => {
    const index = pageAt(scrollY + y);
    const page = pages[index];
    const part = (scrollY + y - page.top) / page.shownHeight;
    const across = (scrollX + innerWidth / 2) / document.documentElement.scrollWidth;
    action();
    if (isFitted) zoom = fitted();
    place();
    scrollTo({ top: page.top + part * page.shownHeight - y, left: across * document.documentElement.scrollWidth - innerWidth / 2, behavior: "instant" });
    update();
  };

  // ---- Pictures

  const scaleOf = (page) => {
    const wanted = zoom * devicePixelRatio;
    const [width, height] = sizeOf(page);
    return Math.min(wanted, Math.sqrt(MOST_PIXELS / (width * height)), LONGEST_SIDE / Math.max(width, height));
  };
  const show = (canvas, picture) => {
    canvas.width = picture.width;
    canvas.height = picture.height;
    canvas.getContext("bitmaprenderer").transferFromImageBitmap(picture);
  };
  const drop = (page, kind) => {
    page[kind]?.canvas.remove();
    page[kind] = undefined;
  };
  const isCurrent = (drawn, scale) => drawn && drawn.scale === scale && drawn.turns === turns;

  const drawWhole = async (index) => {
    const page = pages[index], scale = scaleOf(page), asked = turns;
    const [width, height] = sizeOf(page).map((side) => Math.max(Math.round(side * scale), 1));
    let picture;
    try {
      picture = await file.draw(index, asked, scale, 0, 0, width, height);
    } catch {
      page.isWrong = true;
      if (!page.whole) page.element.append(create("div", { className: "wrong", textContent: "This page cannot be shown." }));
      return;
    }
    if (asked !== turns) return;
    const canvas = create("canvas", { className: "whole" });
    show(canvas, picture);
    drop(page, "whole");
    page.element.prepend(canvas);
    page.whole = { canvas, scale, turns };
  };

  // The part of a page that shows, as [left, top, width, height] in pixels of the screen.
  const partOf = (page) => {
    const ratio = devicePixelRatio, rect = page.element.getBoundingClientRect();
    const left = Math.max(-rect.left, 0), top = Math.max(-rect.top, 0);
    const right = Math.min(innerWidth - rect.left, rect.width), bottom = Math.min(innerHeight - rect.top, rect.height);
    if (right <= left || bottom <= top) return null;
    return [left, top, right - left, bottom - top].map((side) => Math.floor(side * ratio));
  };
  const drawPart = async (index) => {
    const page = pages[index], scale = zoom * devicePixelRatio, ratio = devicePixelRatio, asked = turns;
    const area = partOf(page);
    if (!area || !area[2] || !area[3]) return;
    page.area = area.join();
    const picture = await file.draw(index, asked, scale, ...area).catch(() => null);
    if (!picture || asked !== turns || scale !== zoom * devicePixelRatio) return;
    const canvas = create("canvas");
    show(canvas, picture);
    canvas.style.cssText = `left: ${area[0] / ratio}px; top: ${area[1] / ratio}px; width: ${area[2] / ratio}px; height: ${area[3] / ratio}px;`;
    drop(page, "part");
    page.whole.canvas.after(canvas);
    page.part = { canvas, scale, turns, area: page.area };
  };
  const needsPart = (page) => {
    const wanted = zoom * devicePixelRatio;
    return page.whole && page.whole.scale < wanted * 0.98 && !(isCurrent(page.part, wanted) && page.part.area === partOf(page)?.join());
  };

  // ---- Text and links, which lie over the pictures

  const ruler = document.createElement("canvas").getContext("2d");
  ruler.font = "100px sans-serif";
  const widths = new Map();
  const widthOf = (text) => {
    let width = widths.get(text);
    if (width === undefined) {
      width = ruler.measureText(text).width / 100;
      if (widths.size > 20000) widths.clear();
      widths.set(text, width);
    }
    return width;
  };
  const read = async (index) => {
    const page = pages[index], asked = turns;
    page.read = asked;
    const content = await file.read(index, asked).then(JSON.parse, () => ({ pieces: [], links: [] }));
    if (asked !== turns) return;
    const over = create("div", { className: "over" });
    const [width, height] = sizeOf(page);
    over.style.cssText = `width: ${width}px; height: ${height}px; transform: scale(${zoom});`;
    for (const { text, x, y, width, size, angle, end } of content.pieces) {
      const span = create("span", { textContent: text });
      const own = widthOf(text) * size;
      const stretch = own > 0 && width > 0 ? width / own : 1;
      const turned = Math.abs(angle) > 0.001 ? `rotate(${angle}rad) ` : "";
      span.style.cssText = `left: ${x.toFixed(2)}px; top: ${(y - size * 0.8).toFixed(2)}px; font-size: ${size.toFixed(2)}px; transform: ${turned}scaleX(${stretch.toFixed(4)});`;
      span.dataset.end = end;
      over.append(span);
    }
    for (const { area, url, page: target, top } of content.links) {
      const link = create("a", { href: url ?? `#page=${target + 1}`, rel: "noopener noreferrer", title: url ?? `Page ${target + 1}` });
      link.style.cssText = ["left", "top", "width", "height"].map((side, index) => `${side}: ${area[index].toFixed(2)}px;`).join(" ");
      if (url && parent !== self) link.target = "_blank";
      if (!url) {
        link.addEventListener("click", (event) => {
          event.preventDefault();
          go(target, top);
        });
      }
      over.append(link);
    }
    page.over?.remove();
    page.over = over;
    over.hidden = isFar(index, shown());
    page.element.append(over);
    if (!page.form && content.fields?.length) addForm(index, content.fields);
  };

  // ---- Forms. The fields of a page lie over its picture. What is in them gets into the file when it
  // is saved or printed. Scripts that a file has for its fields are never run.

  // What was filled in, by the key of the field: a text, the state of a box, or what was chosen.
  const filled = new Map();
  // All elements of a field, which can have several places.
  const places = new Map();
  let isLocked = false, isInFile = true, notShown = new Set();

  const put = (element, field, value) => {
    if (field.on !== undefined) element.checked = value === field.on;
    else if (field.kind === "choice") for (const option of element.options) option.selected = [value].flat().includes(option.value);
    else if (element.value !== value) element.value = value;
  };
  const take = (element, field) => {
    if (field.on !== undefined) return element.checked ? field.on : "Off";
    return field.many ? [...element.selectedOptions].map((option) => option.value) : element.value;
  };
  const noteChange = (element, field) => {
    const value = take(element, field);
    filled.set(field.key, value);
    isInFile = false;
    for (const [other, its] of places.get(field.key)) if (other !== element) put(other, its, value);
    // The browser asks before this is lost, and does not put the tab to sleep.
    window.onbeforeunload = (event) => event.preventDefault();
  };
  const fieldElement = (field, index) => {
    if (field.kind === "choice") {
      const select = create("select", { multiple: field.many, size: field.list ? Math.max(Math.floor(field.area[3] / 18), 2) : 1 });
      const values = [field.value].flat();
      const choices = [...field.choices];
      // Such as nothing, or what someone typed in elsewhere.
      if (!field.many) for (const value of values) if (!choices.some(([other]) => other === value)) choices.unshift([value, value]);
      select.append(...choices.map(([value, text]) => create("option", { value, textContent: text, defaultSelected: values.includes(value) })));
      return select;
    }
    if (field.lines) return create("textarea", { defaultValue: field.value });
    if (field.kind === "text") return create("input", { type: "text", defaultValue: field.value });
    const box = create("input", { type: field.kind === "radio" ? "radio" : "checkbox", defaultChecked: field.value === field.on });
    if (field.kind === "radio") box.name = `${index} ${field.key}`;
    return box;
  };
  const addForm = (index, fields) => {
    const page = pages[index];
    const form = create("div", { className: "form" });
    form.style.cssText = `width: ${page.width}px; height: ${page.height}px; transform: scale(${zoom}) ${turned(page)};`;
    for (const field of fields) {
      const element = fieldElement(field, index);
      const [left, top, width, height] = field.area;
      const size = field.size || Math.min(Math.max(field.lines || field.list ? 14 : height * 0.68, 6), 16);
      element.style.cssText = `left: ${left.toFixed(2)}px; top: ${top.toFixed(2)}px; width: ${width.toFixed(2)}px; height: ${height.toFixed(2)}px; font-size: ${size.toFixed(2)}px; text-align: ${["left", "center", "right"][field.side]};`;
      if (field.comb) {
        element.style.fontFamily = "monospace";
        element.style.letterSpacing = `calc(${(width / field.most).toFixed(3)}px - 1ch)`;
        element.style.padding = `0 0 0 calc(${(width / field.most / 2).toFixed(3)}px - 0.5ch)`;
      }
      if (field.kind === "text" && field.most) element.maxLength = field.most;
      element.autocomplete = "off";
      element.setAttribute("aria-label", field.label);
      if (field.label !== field.key) element.title = field.label;
      if (!places.has(field.key)) places.set(field.key, []);
      places.get(field.key).push([element, field]);
      if (filled.has(field.key)) put(element, field, filled.get(field.key));
      element.addEventListener(field.kind === "text" ? "input" : "change", () => noteChange(element, field));
      form.append(element);
    }
    form.hidden = isFar(index, shown());
    page.form = form;
    page.fields = fields;
    page.element.append(form);
  };
  // Until this is done, the file is as it was. Rejects when the fields cannot be filled in.
  const fill = async () => {
    if (isInFile) return;
    isInFile = true;
    try {
      notShown = new Set(JSON.parse(await file.fill(JSON.stringify(Object.fromEntries(filled)))));
    } catch (problem) {
      isInFile = false;
      tell("The form of this file could not be filled in.");
      throw problem;
    }
  };
  const tell = (text) => {
    get("told")?.remove();
    const told = create("div", { id: "told", textContent: text });
    told.setAttribute("role", "status");
    document.body.append(told);
    setTimeout(() => told.remove(), 10000);
  };

  // What is copied has the lines and spaces that the page has.
  document.addEventListener("copy", (event) => {
    const selection = getSelection();
    if (selection.isCollapsed || !selection.rangeCount) return;
    const range = selection.getRangeAt(0);
    let text = "";
    for (let index = 0; index < pages.length; index++) {
      const { over, element } = pages[index];
      if (!over || !range.intersectsNode(element)) continue;
      for (const span of over.children) {
        if (span.localName !== "span" || !range.intersectsNode(span)) continue;
        const node = span.firstChild;
        const from = range.startContainer === node ? range.startOffset : 0;
        const to = range.endContainer === node ? range.endOffset : node.length;
        text += node.data.slice(from, to) + (to === node.length ? span.dataset.end : "");
      }
      if (!text.endsWith("\n")) text += "\n";
    }
    event.clipboardData.setData("text/plain", text.trimEnd());
    event.preventDefault();
  });

  // ---- What is done next. One thing at a time, so that what shows is never waiting for the rest.

  let isPrinting = false, readUpTo = 0, lastScroll = 0;
  const next = () => {
    if (isPrinting) return null;
    const [first, last] = shown();
    const middle = current();
    const near = [middle];
    for (let index = first; index <= last; index++) if (index !== middle) near.push(index);
    const needsWhole = (index) => pages[index] && !pages[index].isWrong && !isCurrent(pages[index].whole, scaleOf(pages[index]));
    const needsText = (index) => pages[index] && pages[index].read !== turns;
    for (const index of near) if (needsWhole(index)) return () => drawWhole(index);
    for (const index of near) if (needsText(index)) return () => read(index);
    if (performance.now() - lastScroll < 120) {
      setTimeout(work, 130);
      return null;
    }
    for (const index of near) if (needsPart(pages[index])) return () => drawPart(index);
    for (const index of [last + 1, first - 1]) {
      if (needsWhole(index)) return () => drawWhole(index);
      if (needsText(index)) return () => read(index);
    }
    while (readUpTo < Math.min(pages.length, MOST_READ) && !needsText(readUpTo)) readUpTo++;
    if (readUpTo < Math.min(pages.length, MOST_READ)) {
      const index = readUpTo;
      return async () => {
        await read(index);
        // The page stays quick for whoever uses it.
        await new Promise((done) => setTimeout(done, 4));
      };
    }
    return null;
  };
  const work = async () => {
    if (isBusy || !pages.length) return;
    isBusy = true;
    try {
      for (let step; (step = next()); ) await step();
    } finally {
      isBusy = false;
    }
  };
  const update = () => {
    if (!pages.length) return;
    const [first, last] = shown();
    for (let index = 0; index < pages.length; index++) {
      const page = pages[index];
      const far = isFar(index, [first, last]);
      if (page.over && page.over.hidden !== far) page.over.hidden = far;
      if (page.form && page.form.hidden !== far) page.form.hidden = far;
      if (far) {
        if (page.whole) drop(page, "whole");
        if (page.part) drop(page, "part");
      } else if (page.part && page.part.scale !== zoom * devicePixelRatio) {
        drop(page, "part");
      }
    }
    if (document.activeElement !== get("page")) get("page").value = current() + 1;
    get("zoom").textContent = `${Math.round(zoom * 100)} %`;
    get("smaller").disabled = zoom <= ZOOMS[0];
    get("larger").disabled = zoom >= ZOOMS.at(-1);
    work();
  };

  let willRemember = 0;
  const remember = () => {
    clearTimeout(willRemember);
    willRemember = setTimeout(() => {
      const index = pageAt(scrollY + BAR);
      const top = (scrollY + BAR - pages[index].top) / zoom;
      history.replaceState({ pdf: { index, top, turns, zoom: isFitted ? null : zoom } }, "");
    }, 250);
  };
  let willUpdate = false;
  addEventListener("scroll", () => {
    lastScroll = performance.now();
    if (!pages.length) return;
    remember();
    if (willUpdate) return;
    willUpdate = true;
    requestAnimationFrame(() => {
      willUpdate = false;
      update();
    });
  }, { passive: true });
  addEventListener("resize", () => pages.length && change(() => {}));

  // ---- The bar

  const resize = (step) => change(() => {
    isFitted = false;
    zoom = (step > 0 ? ZOOMS.find((other) => other > zoom + 0.005) : ZOOMS.findLast((other) => other < zoom - 0.005)) ?? zoom;
  }, innerHeight / 2);
  get("larger").addEventListener("click", () => resize(1));
  get("smaller").addEventListener("click", () => resize(-1));
  get("fit").addEventListener("click", () => change(() => (isFitted = true)));
  get("turn").addEventListener("click", () => change(() => {
    turns = (turns + 1) % 4;
    readUpTo = 0;
    for (const page of pages) {
      drop(page, "whole");
      drop(page, "part");
      page.over?.remove();
      page.over = undefined;
    }
    remember();
  }));
  get("page").addEventListener("focus", (event) => event.target.select());
  get("page").addEventListener("change", (event) => {
    const number = parseInt(event.target.value, 10);
    if (number) go(number - 1);
    event.target.blur();
    update();
  });
  get("page").addEventListener("keydown", (event) => event.key === "Enter" && event.target.blur());
  get("print").addEventListener("click", () => print());
  const save = async () => {
    await fill();
    const url = URL.createObjectURL(await file.file());
    create("a", { href: url, download: name }).click();
    if (isInFile) window.onbeforeunload = null;
    if (filled.size && isLocked) tell("The saved copy is not locked: it opens without a password.");
    setTimeout(() => URL.revokeObjectURL(url), 60000);
  };
  get("save").addEventListener("click", save);
  const toggleOutline = () => {
    const outline = get("outline");
    outline.hidden = !outline.hidden;
    get("contents").setAttribute("aria-expanded", String(!outline.hidden));
  };
  get("contents").addEventListener("click", toggleOutline);
  addEventListener("keydown", (event) => {
    if (event.ctrlKey || event.metaKey || event.altKey || /^(input|textarea|select)$/.test(event.target.localName) || !pages.length) return;
    const isWide = document.documentElement.scrollWidth > innerWidth + 1;
    if (event.key === "ArrowRight" && !isWide) go(pageAt(scrollY + BAR + 10) + 1);
    else if (event.key === "ArrowLeft" && !isWide) go(pageAt(scrollY + BAR - 10));
    else if (event.key === "Escape" && !get("outline").hidden) toggleOutline();
    else return;
    event.preventDefault();
  });

  // ---- Paper. The browser asks with `paper()` until it gets HTML, which has every page as a picture
  // with its text over it. Before that, the answer is [pages that are done, pages].

  const MOST_PRINTED = 1000;
  const pageOf = (node) => Number(node.parentElement?.closest(".page")?.dataset.page ?? 0);
  let paper = null;
  const preparePaper = async () => {
    isPrinting = true;
    const dots = pages.length <= 12 ? 300 : pages.length <= 150 ? 200 : 150;
    const sheets = [];
    try {
      paper = { done: 0 };
      await fill();
      for (const [index, page] of pages.entries()) {
        paper = { done: index };
        const [width, height] = sizeOf(page);
        const picture = await file.print(index, turns, Math.min(dots / 96, Math.sqrt(MOST_PIXELS * 1.5 / (width * height))));
        const { pieces, links, fields } = JSON.parse(await file.read(index, turns));
        const sheet = document.createElement("div");
        sheet.className = "sheet";
        sheet.style.cssText = `--u: min(100vw / ${width}, 100vh / ${height}); width: calc(var(--u) * ${width}); height: calc(var(--u) * ${height});`;
        const at = (side) => `calc(var(--u) * ${side.toFixed(2)})`;
        sheet.append(create("img", { src: picture }));
        for (const { text, x, y, width, size, angle } of pieces) {
          if (Math.abs(angle) > 0.001) continue;
          const span = create("span", { textContent: text });
          span.style.cssText = `left: ${at(x)}; top: ${at(y - size * 0.8)}; font-size: ${at(size)}; transform: scaleX(${(width / (widthOf(text) * size) || 1).toFixed(4)});`;
          sheet.append(span);
        }
        for (const { area, url } of links) {
          if (!url) continue;
          const link = create("a", { href: url });
          link.style.cssText = `left: ${at(area[0])}; top: ${at(area[1])}; width: ${at(area[2])}; height: ${at(area[3])};`;
          sheet.append(link);
        }
        // Letters that the copy of the file has, but no font for.
        const form = create("div", { className: "form" });
        form.style.cssText = `width: ${at(page.width)}; height: ${at(page.height)}; transform: ${turned(page, at) || "none"};`;
        for (const { key, area, value, choices = [], lines, size, side } of fields) {
          if (!notShown.has(key)) continue;
          const texts = [value].flat().map((text) => choices.find(([other]) => other === text)?.[1] ?? text);
          const text = create("div", { textContent: texts.join("\n") });
          const own = size || Math.min(Math.max(lines ? 14 : area[3] * 0.68, 6), 16);
          text.style.cssText = `left: ${at(area[0])}; top: ${at(area[1])}; width: ${at(area[2])}; height: ${at(area[3])}; font-size: ${at(own)}; line-height: ${lines ? 1.15 : at(area[3])}; text-align: ${["left", "center", "right"][side]};`;
          form.append(text);
        }
        if (form.firstChild) sheet.append(form);
        sheets.push(sheet.outerHTML);
      }
      const title = create("title", { textContent: document.title }).outerHTML;
      paper = { html: `<!DOCTYPE html><html><head><meta charset="utf-8">${title}<style>
        html, body { margin: 0; background: #fff; }
        .sheet { position: relative; overflow: clip; margin: 0 auto; break-after: page; break-inside: avoid; }
        img { display: block; width: 100%; height: 100%; }
        span { position: absolute; white-space: pre; line-height: 1; color: transparent; font-family: sans-serif; transform-origin: 0 0; }
        a { position: absolute; display: block; }
        .form { position: absolute; top: 0; left: 0; transform-origin: 0 0; }
        .form div { position: absolute; box-sizing: border-box; overflow: hidden; padding: 0 2px; white-space: pre-wrap; color: #000; font-family: sans-serif; }
      </style></head><body>${sheets.join("")}</body></html>` };
    } catch {
      paper = { html: "" };
    }
    isPrinting = false;
    work();
  };
  Object.defineProperty(window, Symbol.for("sanderling.pdf"), {
    value: Object.freeze({
      save,
      // For finding words: whether a node is in a page above those that show, and going to its page.
      isAbove: (node) => pageOf(node) < shown()[0],
      show: (node) => {
        const page = pages[pageOf(node)];
        if (!page?.over?.hidden) return;
        page.over.hidden = false;
        go(pageOf(node));
      },
      paper: () => {
        if (!pages.length || pages.length > MOST_PRINTED) return null;
        if (!paper) preparePaper();
        const { done, html } = paper;
        if (html === undefined) return [done, pages.length];
        paper = null;
        return html || null;
      },
    }),
  });

  // ---- The start

  const say = (title, text, ...more) => {
    get("note")?.remove();
    const note = create("section", { id: "note" });
    note.append(create("h1", { textContent: title }), create("p", { textContent: text }), ...more);
    main.append(note);
  };
  const askPassword = (isWrong) => new Promise((done) => {
    const form = document.createElement("form");
    const input = create("input", { type: "password", autocomplete: "off" });
    input.setAttribute("aria-label", "Password");
    form.append(input, create("button", { textContent: "Open" }));
    form.addEventListener("submit", (event) => {
      event.preventDefault();
      done(input.value);
    });
    say("This file is locked", isWrong ? "That password is not right. Try again." : "It needs a password to open.", form);
    input.focus();
  });

  const showProgress = () => {
    const part = length ? Math.min(file.received / length, 1) : 1 - 1 / (1 + file.received / 2e6);
    get("progress").style.transform = `scaleX(${Math.max(part, 0.03)})`;
  };
  const start = async () => {
    const timer = setInterval(showProgress, 100);
    let info;
    for (let password = "", isWrong = false; !info; isWrong = true) {
      try {
        info = JSON.parse(await file.open(password));
      } catch (problem) {
        if (problem === "password") {
          clearInterval(timer);
          get("progress").hidden = true;
          password = await askPassword(isWrong);
          continue;
        }
        clearInterval(timer);
        get("progress").hidden = true;
        const button = create("button", { textContent: "Save the file" });
        button.addEventListener("click", save);
        say("This file cannot be shown", problem === "locked" ? "It is locked in a way that Sanderling does not know." : "It is damaged, or it is not a PDF file.", button);
        return;
      }
    }
    clearInterval(timer);
    get("progress").hidden = true;
    get("note")?.remove();
    isLocked = info.lock;
    if (info.title.trim()) {
      document.title = info.title;
      get("name").textContent = info.title;
    }

    pages = info.pages.map(([width, height], index) => {
      const element = create("div", { className: "page" });
      element.dataset.page = index;
      element.setAttribute("role", "region");
      element.setAttribute("aria-label", `Page ${index + 1}`);
      return { width, height, element };
    });
    const before = history.state?.pdf;
    if (before) {
      turns = before.turns;
      isFitted = before.zoom === null;
      zoom = before.zoom ?? zoom;
    }
    if (isFitted) zoom = fitted();
    place();
    main.append(...pages.map((page) => page.element));
    get("count").textContent = `of ${pages.length}`;
    get("page").style.width = `${Math.max(String(pages.length).length, 2) + 3}ch`;
    for (const id of ["page", "smaller", "larger", "fit", "turn", "print"]) get(id).disabled = false;

    if (info.outline.length) {
      get("contents").hidden = false;
      get("outline").append(...info.outline.map(({ level, title, page, top }) => {
        const entry = create("button", { textContent: title || "—", disabled: page === undefined });
        entry.style.paddingLeft = `${8 + Math.min(level, 8) * 14}px`;
        entry.addEventListener("click", () => {
          go(page, top);
          if (innerWidth < 900) toggleOutline();
        });
        return entry;
      }));
    }

    const follow = () => {
      const number = /(?:^#|&)page=(\d+)/.exec(location.hash)?.[1];
      if (number) go(number - 1);
      return !!number;
    };
    addEventListener("hashchange", follow);
    if (before) go(before.index, 0), scrollBy({ top: before.top * zoom + 8, behavior: "instant" });
    else follow();
    update();
  };
  start();
})
