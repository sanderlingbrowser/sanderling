// The reader: a story as a book, with pages that turn. What it shows comes from a web page, so text
// only ever goes in as text, and addresses were checked in `mod.rs`.

const byId = (id) => document.getElementById(id);
const root = document.documentElement;
const view = byId("view"), book = byId("book");

const ask = async (wish) => {
  const answer = await fetch("/_ask?" + encodeURIComponent(JSON.stringify(wish)));
  return answer.json();
};

const element = (name, properties = {}, ...children) => {
  const made = document.createElement(name);
  Object.assign(made, properties);
  made.append(...children);
  return made;
};

const SVG = "http://www.w3.org/2000/svg";
const drawing = (path) => {
  const svg = document.createElementNS(SVG, "svg");
  svg.setAttribute("viewBox", "0 0 20 20");
  svg.setAttribute("aria-hidden", "true");
  const line = document.createElementNS(SVG, "path");
  line.setAttribute("d", path);
  svg.append(line);
  return svg;
};

// In pixels.
const SIZES = [14, 16, 18, 20, 22, 25, 28, 32, 37, 43];
// How many times the size of the text a column is wide.
const WIDTHS = { narrow: 27, normal: 33, wide: 41 };
const LEADINGS = { tight: 1.42, normal: 1.6, loose: 1.85 };
const WORDS_PER_MINUTE = 238;
const LETTERS_PER_MINUTE = 500;

let story, look, minutes = 0;
// The parts that text can be counted in, in order.
let blocks = [];
let page = 0, pages = 1, step = 1;
// Where the reader is: a block, and how many letters into it.
let place = { block: 0, offset: 0 };

// The story

const spans = (pieces) => pieces.map(({ text, b, i, c, s, sup, sub, href }) => {
  let made = document.createElement("span");
  text.split("\n").forEach((line, index) => {
    if (index) made.append(element("br"));
    made.append(line);
  });
  made = made.childNodes.length === 1 ? made.firstChild : made;
  for (const [is, name] of [[c, "code"], [sup, "sup"], [sub, "sub"], [s, "s"], [i, "i"], [b, "b"]]) {
    if (is) made = element(name, {}, made);
  }
  return href ? element("a", { href, rel: "noreferrer" }, made) : made;
});

const counted = (made) => {
  made.dataset.block = blocks.length;
  blocks.push(made);
  return made;
};

const picture = ({ src, alt, width, height, caption = [] }) => {
  const image = element("img", { src, alt, decoding: "async" });
  if (width && height) {
    image.className = "is-sized";
    image.style.setProperty("--width", width);
    image.style.setProperty("--ratio", width / height);
  }
  const figure = element("figure", { className: "picture" }, image);
  image.onerror = () => {
    figure.parentElement?.classList.remove("has-cover");
    figure.remove();
    later();
  };
  if (!width || !height) image.onload = later;
  if (caption.length) figure.append(element("figcaption", {}, ...spans(caption)));
  return figure;
};

const make = (block) => {
  switch (block.type) {
    case "text": return counted(element("p", {}, ...spans(block.spans)));
    case "heading": return counted(element("h" + block.level, {}, ...spans(block.spans)));
    case "quote": return element("blockquote", {}, ...block.blocks.map(make));
    case "list": {
      const items = block.items.map((item) => element("li", {}, ...item.map(make)));
      return element(block.ordered ? "ol" : "ul", block.ordered ? { start: block.start } : {}, ...items);
    }
    case "picture": return picture(block);
    case "code": return counted(element("pre", {}, block.text));
    case "rule": return element("hr");
    case "film": return element("a", { className: "film", href: block.href, rel: "noreferrer" }, drawing("M3 4.500h14v11H3zM8.500 7.500v5l4-2.500z"), block.title);
    case "table": {
      const rows = block.rows.map((cells) => element("tr", {}, ...cells.map(({ head, span, spans: pieces }) =>
        element(head ? "th" : "td", { colSpan: span }, ...spans(pieces)))));
      const table = element("table", {}, element("tbody", {}, ...rows));
      if (block.caption.length) table.prepend(element("caption", {}, ...spans(block.caption)));
      return element("div", { className: "table", tabIndex: 0 }, table);
    }
  }
  return "";
};

const dateOf = (text) => {
  const date = new Date(text);
  return text && !isNaN(date) ? date.toLocaleDateString(undefined, { year: "numeric", month: "long", day: "numeric" }) : "";
};

const show = (address) => {
  const made = story.blocks.map(make);
  const words = blocks.map((block) => block.textContent).join(" ");
  // Chinese and Japanese have no spaces between words.
  const letters = (words.match(/[\u3040-\u30ff\u3400-\u9fff]/g) ?? []).length;
  const others = (words.replace(/[\u3040-\u30ff\u3400-\u9fff]/g, " ").match(/\S+/g) ?? []).length;
  minutes = Math.max(1, letters / LETTERS_PER_MINUTE + others / WORDS_PER_MINUTE);

  const title = element("header", { className: "title" });
  title.append(element("p", { className: "from" }, story.site));
  title.append(element("h1", { className: story.title.length > 90 ? "is-long" : "" }, story.title));
  if (story.summary) title.append(element("p", { className: "summary" }, story.summary));
  const by = element("p", { className: "by" });
  if (story.author) by.append(element("b", {}, story.author), element("br"));
  by.append(element("bdi", {}, [dateOf(story.published), `${Math.round(minutes)} min read`].filter(Boolean).join(" · ")));
  title.append(by);
  if (story.cover) {
    title.append(picture({ src: story.cover, alt: "" }));
    title.classList.add("has-cover");
  } else if (story.blocks[0]?.type === "picture" && made[0].className === "picture") {
    title.append(made.shift());
    title.classList.add("has-cover");
  }

  const first = made.find((block) => block.nodeName === "P");
  if (first && first === made.find((block) => block.className !== "picture") && /^\p{Script=Latin}/u.test(first.textContent) && first.textContent.length > 160) {
    const text = document.createTreeWalker(first, NodeFilter.SHOW_TEXT).nextNode();
    const [letter = ""] = text.data;
    text.data = text.data.slice(letter.length);
    first.prepend(element("span", { className: "cap" }, letter));
  }
  const end = element("footer", { className: "end" }, element("a", { href: address, rel: "noreferrer" }, "Open the original page"));
  book.append(title, ...made, end);
  book.lang = story.language;
  book.dir = story.is_right_to_left ? "rtl" : "ltr";
  document.title = story.title;
  byId("running").textContent = story.title;
  byId("site").textContent = story.site;
  fillContents();
};

// Pages

const isPaged = () => look.layout === "pages";
// Columns go on to the left where text does.
const direction = () => (story.is_right_to_left ? -1 : 1);

const rangeAt = ({ block, offset }) => {
  const from = blocks[Math.min(block, blocks.length - 1)];
  if (!from) return null;
  const walker = document.createTreeWalker(from, NodeFilter.SHOW_TEXT);
  const range = document.createRange();
  let last = null;
  for (let node; (node = walker.nextNode()); offset -= node.data.length) {
    last = node;
    if (offset < node.data.length) {
      range.setStart(node, Math.max(0, offset));
      range.setEnd(node, Math.max(0, offset) + 1);
      return range;
    }
  }
  if (!last) return null;
  range.setStart(last, Math.max(0, last.data.length - 1));
  range.setEnd(last, last.data.length);
  return range;
};

// How far into the book something is, from its start.
const far = (rect) => {
  const whole = book.getBoundingClientRect();
  return direction() > 0 ? rect.left - whole.left : whole.right - rect.right;
};

const pageOf = (where) => {
  // What is before the first block is the title.
  if (!where.block && !where.offset) return 0;
  const rect = rangeAt(where)?.getBoundingClientRect();
  return rect ? Math.max(0, Math.min(pages - 1, Math.floor((far(rect) + 1) / step))) : 0;
};

// The first letter on the page that shows, or under the upper edge when scrolling.
const findPlace = () => {
  const isBefore = (rect) => isPaged() ? far(rect) + 1 < page * step : rect.bottom < 60;
  const rectsOf = (block) => block.getClientRects();
  if (isPaged() ? page === 0 : scrollY < 40) return { block: 0, offset: 0 };
  let low = 0, high = blocks.length - 1;
  while (low < high) {
    const middle = (low + high) >> 1;
    const rects = rectsOf(blocks[middle]);
    const rect = rects[rects.length - 1];
    if (!rect || isBefore(rect)) low = middle + 1;
    else high = middle;
  }
  const length = blocks[low]?.textContent.length ?? 0;
  let start = 0, end = length;
  while (start < end) {
    const middle = (start + end) >> 1;
    const rect = rangeAt({ block: low, offset: middle })?.getBoundingClientRect();
    if (rect && isBefore(rect)) start = middle + 1;
    else end = middle;
  }
  return { block: low, offset: Math.min(start, Math.max(0, length - 1)) };
};

const layOut = () => {
  const size = SIZES[look.size];
  const style = root.style;
  root.classList.toggle("pages", isPaged());
  root.classList.toggle("scrolls", !isPaged());
  root.classList.toggle("is-justified", look.is_justified);
  root.classList.remove("is-turning");
  root.dataset.font = look.font;
  style.setProperty("--size", `${size}px`);
  style.setProperty("--leading", LEADINGS[look.leading]);
  const most = Math.round(size * WIDTHS[look.width]);
  if (!isPaged()) {
    style.setProperty("--column", `${most}px`);
    pages = 1;
    return;
  }
  const edge = Math.max(28, Math.min(72, innerWidth * 0.05));
  const room = innerWidth - 2 * edge;
  const gap = Math.round(Math.max(48, size * 3.2));
  const isOpen = room >= 2 * size * 22 + gap;
  const column = Math.floor(Math.min(most, isOpen ? (room - gap) / 2 : room));
  const sheet = isOpen ? 2 * column + gap : column;
  root.classList.toggle("is-open", isOpen);
  style.setProperty("--sheet", `${sheet}px`);
  style.setProperty("--column", `${column}px`);
  style.setProperty("--gap", `${gap}px`);
  style.setProperty("--edge", `${Math.max(edge, (innerWidth - sheet) / 2 - 12)}px`);
  style.setProperty("--tallest", `${Math.round(view.clientHeight * 0.6)}px`);
  step = sheet + gap;
  if (isOpen) fillTitlePage();
  const end = far(book.lastElementChild.getBoundingClientRect());
  pages = Math.max(1, Math.floor((end + 1) / step) + 1);
};

// The left page of the first two is for the title alone: its picture takes the room that is left, and
// all of it stands a little above the middle.
const fillTitlePage = () => {
  const title = book.firstElementChild;
  if (!title.classList.contains("has-cover")) return;
  const style = root.style;
  const room = view.clientHeight;
  style.setProperty("--sink", "0px");
  style.setProperty("--cover", "0px");
  const words = title.getBoundingClientRect().height;
  style.setProperty("--cover", `${Math.max(120, Math.floor(room - words - 8))}px`);
  const left = room - title.getBoundingClientRect().height;
  style.setProperty("--sink", `${Math.max(0, Math.floor(left * 0.4) - 1)}px`);
};

// After something has changed its size, with the same words on the page as before.
const again = () => {
  layOut();
  if (isPaged()) {
    go(pageOf(place), { isQuiet: true });
  } else {
    const rect = place.block || place.offset ? rangeAt(place)?.getBoundingClientRect() : null;
    scrollTo(0, rect ? rect.top + scrollY - 90 : 0);
    tell();
  }
};
let waiting = 0;
const later = () => {
  cancelAnimationFrame(waiting);
  waiting = requestAnimationFrame(again);
};

const go = (to, { isQuiet = false } = {}) => {
  const next = Math.max(0, Math.min(pages - 1, to));
  // Turning is for neighbours. Anything farther away would only rush by.
  root.classList.toggle("is-turning", !isQuiet && Math.abs(next - page) === 1);
  page = next;
  root.style.setProperty("--shift", `${-direction() * page * step}px`);
  if (!isQuiet) {
    place = findPlace();
    keep();
  }
  tell();
};

const turn = (by) => {
  hideNote();
  if (!isPaged()) {
    scrollBy({ top: by * (innerHeight - 120), behavior: "smooth" });
    return;
  }
  root.classList.add("is-reading");
  go(page + by);
};

// What is written around the book.
const tell = () => {
  const paged = isPaged();
  const all = document.documentElement.scrollHeight - innerHeight;
  const done = paged ? (pages > 1 ? page / (pages - 1) : 1) : all > 0 ? Math.min(1, scrollY / all) : 1;
  const left = paged ? minutes * (pages - 1 - page) / pages : minutes * (1 - done);
  byId("page").textContent = paged ? `Page ${page + 1} of ${pages}` : `${Math.round(done * 100)} %`;
  const isDone = paged ? page === pages - 1 : done > 0.995;
  byId("left").textContent = isDone ? "The end" : left < 1 ? "Less than a minute left" : `${Math.round(left)} min left`;
  const bar = byId("progress");
  bar.max = paged ? pages - 1 : 1000;
  bar.value = paged ? page : Math.round(done * 1000);
  byId("previous").disabled = page === 0;
  byId("next").disabled = page >= pages - 1;
  root.classList.toggle("is-inside", paged ? page > 0 : scrollY > 200);
  markContents();
};

// The place is kept by the browser, for the next time.
let keeping = 0;
const keep = () => {
  clearTimeout(keeping);
  keeping = setTimeout(keepNow, 500);
};
const keepNow = () => {
  clearTimeout(keeping);
  keeping = 0;
  const isDone = isPaged() && pages > 1 && page === pages - 1;
  ask({ keep: { ...place, is_done: isDone } }).catch(() => {});
};
addEventListener("pagehide", () => keeping && keepNow());

// Contents

const fillContents = () => {
  const headings = blocks.filter((block) => /^H[234]$/.test(block.nodeName));
  byId("contents-button").hidden = headings.length < 2;
  byId("contents").replaceChildren(...headings.map((heading) => {
    const button = element("button", { type: "button", className: `level-${heading.nodeName[1]}` }, heading.textContent);
    button.onclick = () => {
      close();
      place = { block: Number(heading.dataset.block), offset: 0 };
      if (isPaged()) go(pageOf(place));
      else again();
    };
    button.dataset.to = heading.dataset.block;
    return button;
  }));
};
const markContents = () => {
  let current = null;
  const end = isPaged() ? (page + 1) * step : 0;
  for (const button of byId("contents").children) {
    button.removeAttribute("aria-current");
    const rect = byId("contents").hidden ? null : blocks[button.dataset.to].getBoundingClientRect();
    if (rect && (isPaged() ? far(rect) < end : rect.top < 120)) current = button;
  }
  current?.setAttribute("aria-current", "true");
};

// How it looks

const dark = matchMedia("(prefers-color-scheme: dark)");
const color = () => {
  root.dataset.paper = look.paper === "auto" ? (dark.matches ? "night" : "paper") : look.paper;
};
dark.addEventListener("change", color);

const change = (changes) => {
  look = { ...look, ...changes };
  ask({ look }).catch(() => {});
  color();
  fillLook();
  again();
};

const choices = (name, all, className = "") => element("div", { className: `choices ${className}`, role: "group" },
  ...all.map(([value, label, before]) => {
    const button = element("button", { type: "button" }, ...(before ? [before] : []), label);
    button.setAttribute("aria-pressed", String(look[name] === value));
    button.onclick = () => change({ [name]: value });
    button.dataset.choice = `${name}-${value}`;
    return button;
  }));
const swatch = (background) => {
  const made = element("i");
  made.style.background = background;
  return made;
};
const sample = (family) => {
  const made = element("big", {}, "Aa");
  made.style.fontFamily = family;
  return made;
};

const fillLook = () => {
  const focused = document.activeElement?.dataset?.choice;
  const smaller = element("button", { type: "button", disabled: look.size === 0, onclick: () => resize(-1) }, "A");
  const larger = element("button", { type: "button", disabled: look.size === SIZES.length - 1, onclick: () => resize(1) }, "A");
  smaller.setAttribute("aria-label", "Smaller text");
  larger.setAttribute("aria-label", "Larger text");
  smaller.dataset.choice = "smaller";
  larger.dataset.choice = "larger";
  smaller.style.fontSize = ".875rem";
  larger.style.fontSize = "1.375rem";
  const dots = element("span", {}, ...SIZES.map((_, index) => element("i", { className: index === look.size ? "is-on" : "" })));
  byId("look").replaceChildren(
    element("h2", {}, "Paper"),
    choices("paper", [
      ["auto", "Auto", swatch("linear-gradient(135deg, #fbf8f1 50%, #121314 50%)")], ["paper", "Paper", swatch("#fbf8f1")],
      ["sepia", "Sepia", swatch("#f1e4cb")], ["grey", "Gray", swatch("#3a3b3e")], ["night", "Night", swatch("#121314")],
    ], "papers"),
    element("h2", {}, "Text size"),
    element("div", { className: "stepper" }, smaller, dots, larger),
    element("h2", {}, "Font"),
    choices("font", [["book", "Book", sample("Reader Serif")], ["clear", "Clear", sample("Reader Sans")], ["system", "System", sample("system-ui")]]),
    element("h2", {}, "Line spacing"),
    choices("leading", [["tight", "Tight"], ["normal", "Normal"], ["loose", "Loose"]]),
    element("h2", {}, "Column width"),
    choices("width", [["narrow", "Narrow"], ["normal", "Normal"], ["wide", "Wide"]]),
    element("h2", {}, "Turn or scroll"),
    choices("layout", [["pages", "Pages"], ["scroll", "Scroll"]]),
    element("h2", {}, "Edges"),
    choices("is_justified", [[false, "Ragged"], [true, "Even"]]),
  );
  if (focused) document.querySelector(`[data-choice="${focused}"]`)?.focus();
};
const resize = (by) => {
  const size = Math.max(0, Math.min(SIZES.length - 1, look.size + by));
  if (size !== look.size) change({ size });
};

// Reading aloud. The browser has the voice, and says here how far it is.

const ICONS = {
  previous: "M14 5l-6 5 6 5zM5.500 5v10", next: "M6 5l6 5-6 5zM14.500 5v10",
  pause: "M7 5v10M13 5v10", resume: "M7 4.500l8 5.500-8 5.500z", stop: "M5.500 5.500l9 9M14.500 5.500l-9 9",
};
const aloud = (wish) => ask({ aloud: wish }).catch(() => {});
let heardAt = "", drawn = "", marks = [], mustFollow = false;

const unmark = () => {
  for (const mark of marks) {
    const around = mark.parentNode;
    mark.replaceWith(...mark.childNodes);
    around?.normalize();
  }
  marks = [];
};
const markSentence = ([block, start, end]) => {
  const walker = document.createTreeWalker(blocks[block], NodeFilter.SHOW_TEXT);
  const pieces = [];
  let from = 0;
  for (let node; (node = walker.nextNode()); from += node.data.length) {
    const first = Math.max(0, start - from), last = Math.min(node.data.length, end - from);
    if (first < last) pieces.push([node, first, last]);
  }
  for (const [node, first, last] of pieces) {
    const range = document.createRange();
    range.setStart(node, first);
    range.setEnd(node, last);
    const mark = element("mark");
    range.surroundContents(mark);
    marks.push(mark);
  }
};
const isShown = (where) => {
  if (isPaged()) return pageOf(where) === page;
  const rect = rangeAt(where)?.getBoundingClientRect();
  return rect && rect.bottom > 50 && rect.top < innerHeight - 50;
};

const follow = (at) => {
  const now = JSON.stringify(at ?? "");
  if (now === heardAt) return;
  // Who has gone to another page in the meantime stays there.
  const before = marks.length && heardAt && JSON.parse(heardAt);
  const wasShown = mustFollow || !before || isShown({ block: before[0], offset: before[1] });
  mustFollow = false;
  heardAt = now;
  unmark();
  if (!at || !blocks[at[0]]) return;
  markSentence(at);
  const where = { block: at[0], offset: at[1] };
  if (!wasShown || isShown(where)) return;
  if (isPaged()) go(pageOf(where));
  else scrollBy({ top: marks[0].getBoundingClientRect().top - innerHeight * 0.25, behavior: "smooth" });
};

window.heard = (news) => {
  const player = byId("player");
  root.classList.toggle("is-heard", Boolean(news));
  byId("aloud-button").setAttribute("aria-pressed", String(Boolean(news)));
  player.hidden = !news;
  follow(news?.at);
  const { at, ...shown } = news ?? {};
  // The buttons stay the same ones from sentence to sentence, for the mouse and the focus.
  if (drawn === JSON.stringify(shown)) return;
  drawn = JSON.stringify(shown);
  const focused = document.activeElement?.dataset?.aloud;
  const button = (wish, label, icon, className = "") => {
    const made = element("button", { type: "button", className }, icon ?? label);
    made.dataset.aloud = wish === "resume" ? "pause" : wish;
    if (icon) {
      made.title = label;
      made.setAttribute("aria-label", label);
    }
    made.onclick = () => {
      mustFollow = wish === "next" || wish === "previous";
      aloud(wish);
    };
    return made;
  };
  const icon = (wish, label) => button(wish, label, drawing(ICONS[wish]));
  const buttons = {
    needs_download: () => [element("span", {}, `Reading aloud needs a voice (${news.size} MB). It runs on this computer.`),
      button("download", "Download", null, "main"), button("stop", "Not now")],
    downloading: () => [element("span", {}, `Getting the voice… ${news.percent} %`), button("stop", "Cancel")],
    failed: () => [element("span", {}, news.error), button("stop", "OK", null, "main")],
  }[news?.phase] ?? (() => news ? [
    icon("previous", "Previous paragraph"), news.phase === "paused" ? icon("resume", "Go on") : icon("pause", "Pause"),
    icon("next", "Next paragraph"), button("speed", `Speed ${news.speed}×`, `${news.speed}×`, "speed"), icon("stop", "Stop reading aloud"),
  ] : []);
  player.replaceChildren(...buttons());
  if (focused) player.querySelector(`[data-aloud="${focused}"]`)?.focus();
};

// From the first paragraph that begins on this page.
byId("aloud-button").onclick = () => {
  if (root.classList.contains("is-heard")) return aloud("stop");
  const { block, offset } = findPlace();
  if (!block && !offset) return aloud({ read: null });
  const isNextHere = offset && blocks[block + 1] && isShown({ block: block + 1, offset: 0 });
  aloud({ read: isNextHere ? block + 1 : block });
};

// Panels, notes and large pictures

const PANELS = [["contents", "contents-button"], ["look", "look-button"]];
// Returns whether something was open.
const close = () => {
  let wasOpen = false;
  for (const [panel, button] of PANELS) {
    wasOpen ||= !byId(panel).hidden;
    byId(panel).hidden = true;
    byId(button).setAttribute("aria-expanded", "false");
  }
  const large = byId("large");
  large?.remove();
  return wasOpen || Boolean(large);
};
for (const [panel, button] of PANELS) {
  byId(button).onclick = () => {
    const isOpen = !byId(panel).hidden;
    close();
    if (isOpen) return;
    byId(panel).hidden = false;
    byId(button).setAttribute("aria-expanded", "true");
    markContents();
  };
}

let noteEnds = 0;
const hideNote = () => {
  clearTimeout(noteEnds);
  byId("note").hidden = true;
};
const note = (text, label, action) => {
  const button = element("button", { type: "button" }, label);
  button.onclick = () => {
    hideNote();
    action();
  };
  byId("note").replaceChildren(text, button);
  byId("note").hidden = false;
  clearTimeout(noteEnds);
  noteEnds = setTimeout(hideNote, 6000);
};

const enlarge = (image) => {
  close();
  const large = element("div", { id: "large" }, element("img", { src: image.src, alt: image.alt }));
  large.onclick = close;
  document.body.append(large);
};

// Keys, the mouse and fingers

byId("leave").onclick = () => ask("leave").catch(() => {});
byId("previous").onclick = () => turn(-1);
byId("next").onclick = () => turn(1);
byId("progress").oninput = ({ target }) => {
  if (isPaged()) go(Number(target.value));
  else scrollTo(0, target.value / 1000 * (document.documentElement.scrollHeight - innerHeight));
};

addEventListener("keydown", (event) => {
  if (!story || event.ctrlKey || event.metaKey || event.altKey) return;
  const { key, shiftKey, target } = event;
  const isOnControl = target.closest?.("button, a, input, .panel");
  if (key === "Escape") {
    if (close()) event.preventDefault();
    hideNote();
    return;
  }
  if (key === "+" || key === "=") resize(1);
  else if (key === "-") resize(-1);
  else if (target.nodeName === "INPUT" || (isOnControl && (key === " " || key === "Enter"))) return;
  else if (!isPaged()) return;
  else if (key === "ArrowRight") turn(direction());
  else if (key === "ArrowLeft") turn(-direction());
  else if (key === "PageDown" || key === "ArrowDown" || (key === " " && !shiftKey)) turn(1);
  else if (key === "PageUp" || key === "ArrowUp" || key === " ") turn(-1);
  else if (key === "Home") go(0);
  else if (key === "End") go(pages - 1);
  else return;
  event.preventDefault();
});

// A whole push of a wheel or a touchpad turns one page, however long it goes on.
let pushed = 0, turnedAt = 0, pushedAt = 0;
addEventListener("wheel", (event) => {
  if (!story || !isPaged() || event.ctrlKey || event.target.closest(".panel, .table")) return;
  event.preventDefault();
  const now = event.timeStamp;
  const by = (Math.abs(event.deltaX) > Math.abs(event.deltaY) ? event.deltaX * direction() : event.deltaY) * (event.deltaMode ? 30 : 1);
  if (now - pushedAt > 160 || Math.sign(by) !== Math.sign(pushed)) pushed = 0;
  const isGoingOn = now - turnedAt < 320 || (now - pushedAt < 80 && Math.abs(by) < 40 && now - turnedAt < 900);
  pushedAt = now;
  if (isGoingOn) return;
  pushed += by;
  if (Math.abs(pushed) < 50) return;
  turn(Math.sign(pushed));
  pushed = 0;
  turnedAt = now;
}, { passive: false });

let pressed = null;
addEventListener("pointerdown", (event) => {
  const { target } = event;
  const isOutside = !target.closest(".panel, .bar, #large");
  const wasOpen = isOutside && !target.closest("#note") && !byId("large") && close();
  pressed = wasOpen || !isOutside || event.button || target.closest("a, button, .table") ? null : { x: event.clientX, y: event.clientY };
});
addEventListener("pointerup", (event) => {
  const from = pressed;
  pressed = null;
  if (!from || !story) return;
  const across = event.clientX - from.x, down = event.clientY - from.y;
  if (event.pointerType === "touch" && isPaged() && Math.abs(across) > 45 && Math.abs(across) > Math.abs(down)) {
    return turn(-Math.sign(across) * direction());
  }
  if (Math.hypot(across, down) > 6) return;
  const image = event.target.closest(".picture img");
  if (image) return enlarge(image);
  // A click that takes a selection away, or a double click on a word, turns nothing.
  const at = event.timeStamp;
  const hadSelection = !getSelection().isCollapsed;
  clearTimeout(clicked);
  if (!isPaged() || hadSelection || at - clickedAt < 400) {
    clickedAt = at;
    return;
  }
  clickedAt = at;
  const isBack = (event.clientX < innerWidth * 0.33) === (direction() > 0);
  clicked = setTimeout(() => getSelection().isCollapsed && turn(isBack ? -1 : 1), event.pointerType === "touch" ? 0 : 220);
});
let clicked = 0, clickedAt = -1000;

// The bars come when the mouse goes there.
addEventListener("pointermove", ({ clientY }) => {
  if (clientY < 70 || clientY > innerHeight - 60) root.classList.remove("is-reading");
});
document.addEventListener("focusin", ({ target }) => {
  if (target.closest(".bar")) root.classList.remove("is-reading");
  // To what the Tab key has reached on another page.
  if (isPaged() && target !== book && book.contains(target)) bring();
});

// Finding words scrolls the box that hides the other pages. That page is turned to instead.
const bring = () => {
  const by = Math.round(view.scrollLeft / step);
  if (!view.scrollLeft && !view.scrollTop) return;
  const exact = view.scrollLeft;
  view.scrollTo(0, 0);
  if (isPaged() && exact) go(page + (by || Math.sign(exact)) * direction());
};
view.addEventListener("scroll", bring);
let scrolled = 0;
addEventListener("scroll", () => {
  if (!story || isPaged()) return;
  cancelAnimationFrame(scrolled);
  scrolled = requestAnimationFrame(() => {
    place = findPlace();
    keep();
    tell();
  });
}, { passive: true });
addEventListener("resize", () => story && later());

(async () => {
  const answer = await ask("get");
  if (answer.gone) {
    // The story is not in memory any more, such as after a restart. The page still is where it was.
    location.replace(answer.gone);
    return;
  }
  ({ story, look } = answer);
  color();
  fillLook();
  show(answer.address);
  byId("aloud-button").hidden = !answer.is_audible;
  document.body.hidden = false;
  if (answer.place && !answer.place.is_done && (answer.place.block || answer.place.offset)) place = answer.place;
  again();
  view.focus({ preventScroll: true });
  if (place.block || place.offset) {
    note("You are back where you stopped.", "Start over", () => {
      place = { block: 0, offset: 0 };
      if (isPaged()) go(0);
      else scrollTo(0, 0);
    });
  }
  await document.fonts.ready;
  again();
})();
