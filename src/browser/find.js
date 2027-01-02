// Finds words on the page and marks them. Runs in the page as `(code)(words, action)`, and answers
// with [which one is current, from 1, how many there are], or with null once it is closed.
//
// The marks lie over the page in an element of their own, so that the page's own elements stay as
// they are. There are only as many as fit on the screen.
(words, action) => {
  const KEY = Symbol.for("sanderling.find");
  const MOST = 10000;
  const SKIPPED = new Set(["SCRIPT", "STYLE", "NOSCRIPT", "TEMPLATE", "TEXTAREA", "SELECT", "IFRAME", "OBJECT", "svg", "HEAD", "TITLE"]);
  const old = window[KEY];
  const pdf = window[Symbol.for("sanderling.pdf")];

  if (action === "close") {
    if (!old) return null;
    old.close();
    const range = old.ranges[old.current];
    if (range) {
      // What was found stays selected, for copying it.
      const selection = getSelection();
      selection.removeAllRanges();
      selection.addRange(range);
    }
    return null;
  }

  // The text of the page in one piece, with where each part of it is from.
  const read = () => {
    const nodes = [], starts = [], parts = [];
    let length = 0;
    const add = (text, node) => {
      nodes.push(node);
      starts.push(length);
      parts.push(text);
      length += text.length;
    };
    const walk = (parent) => {
      for (let node = parent.firstChild; node; node = node.nextSibling) {
        if (node.nodeType === Node.TEXT_NODE) {
          if (node.data) add(node.data, node);
        } else if (node.nodeType === Node.ELEMENT_NODE && !SKIPPED.has(node.nodeName)) {
          // The page that shows a PDF file has an element for each line, and says what is between them.
          const end = pdf && node.dataset.end;
          if (end !== undefined && end !== null) {
            walk(node);
            add(end ? " " : "", null);
            continue;
          }
          const style = getComputedStyle(node);
          // Pages of a PDF file that are far away have their text, but do not show it.
          if (style.display === "none" && !(pdf && node.className === "over")) continue;
          const isInline = style.display.startsWith("inline") || style.display === "contents";
          // Nothing that is looked for has this in it, so nothing is found over two paragraphs.
          if (!isInline || node.nodeName === "BR") add("\0", null);
          if (node.shadowRoot) walk(node.shadowRoot);
          walk(node);
          if (!isInline) add("\0", null);
        }
      }
    };
    walk(document.body ?? document.documentElement);
    return { nodes, starts, text: parts.join("") };
  };

  const search = () => {
    const pattern = words.trim() === "" ? words.replace(/\s+/g, "\\s+")
      : words.split(/\s+/).map((word) => word.replace(/[\\^$.*+?()[\]{}|\/]/g, "\\$&")).join("\\s+");
    const finder = new RegExp(pattern, "giu");
    const { nodes, starts, text } = read();
    // The part that a place in the text is in.
    let part = 0;
    const locate = (place, isEnd) => {
      while (part + 1 < starts.length && (isEnd ? starts[part + 1] < place : starts[part + 1] <= place)) part++;
      return [nodes[part], place - starts[part]];
    };
    const ranges = [];
    for (let match; ranges.length < MOST && (match = finder.exec(text)); ) {
      if (!match[0]) {
        finder.lastIndex++;
        continue;
      }
      const [start, startOffset] = locate(match.index, false);
      const [end, endOffset] = locate(match.index + match[0].length, true);
      if (!start || !end || !pdf && getComputedStyle(start.parentElement ?? document.body).visibility !== "visible") continue;
      const range = document.createRange();
      range.setStart(start, startOffset);
      range.setEnd(end, endOffset);
      ranges.push(range);
    }
    return ranges;
  };

  const isShown = (rect) => rect.width > 0 && rect.bottom > 0 && rect.right > 0 && rect.top < innerHeight && rect.left < innerWidth;

  // Whether some of it can be seen, also inside of boxes that scroll.
  const isInView = (range) => {
    const { left, top, right, bottom } = range.getBoundingClientRect();
    if (pdf && right === left) return false;
    const x = (left + right) / 2, y = (top + bottom) / 2;
    if (x < 0 || x > innerWidth || y < 0 || y > innerHeight) return false;
    for (let box = range.startContainer.parentElement; box; box = box.parentElement ?? box.getRootNode().host) {
      if (box === document.body || box === document.documentElement) break;
      if (getComputedStyle(box).overflowY === "visible") continue;
      const area = box.getBoundingClientRect();
      if (x < area.left || x > area.right || y < area.top || y > area.bottom) return false;
    }
    return true;
  };

  const make = () => {
    const host = document.createElement("div");
    host.style.cssText = "all: initial !important; position: fixed !important; inset: 0 !important; z-index: 2147483647 !important; pointer-events: none !important; overflow: hidden !important;";
    host.setAttribute("aria-hidden", "true");
    const root = host.attachShadow({ mode: "closed" });
    const state = { words: "", ranges: [], current: -1, host, seen: "" };
    // Marks what is on the screen.
    state.mark = () => {
      const marks = [];
      const { ranges, current } = state;
      const draw = (index) => {
        let isBelow = false;
        for (const rect of ranges[index].getClientRects()) {
          isBelow = rect.top > innerHeight;
          if (isShown(rect)) marks.push([rect.left, rect.top, rect.width, rect.height, index === current]);
        }
        return isBelow;
      };
      // They mostly come in the order of the page, so the search for the first on the screen can
      // skip. Columns make it miss some, which is why it starts early and ends late.
      let first = 0, step = 512;
      while (step > 0) {
        while (first + step < ranges.length && ranges[first + step].getBoundingClientRect().bottom < -innerHeight) first += step;
        step >>= 1;
      }
      for (let index = first, below = 0; index < ranges.length && below < 50; index++) {
        below = draw(index) ? below + 1 : 0;
      }
      if (current >= 0 && !marks.some((mark) => mark[4])) draw(current);
      const seen = JSON.stringify(marks);
      if (seen === state.seen) return;
      state.seen = seen;
      root.replaceChildren(...marks.map(([left, top, width, height, isCurrent]) => {
        const mark = document.createElement("div");
        mark.style.cssText = `position: absolute; left: ${left}px; top: ${top}px; width: ${width}px; height: ${height}px; border-radius: 2px; background: ${isCurrent ? "rgba(255, 106, 0, 0.55)" : "rgba(255, 214, 0, 0.42)"};`;
        return mark;
      }));
    };
    let isWaiting = false;
    const later = () => {
      if (isWaiting) return;
      isWaiting = true;
      requestAnimationFrame(() => {
        isWaiting = false;
        if (window[KEY] === state) state.mark();
      });
    };
    addEventListener("scroll", later, { capture: true, passive: true });
    addEventListener("resize", later);
    // For pages that move by themselves.
    const timer = setInterval(later, 500);
    state.close = () => {
      removeEventListener("scroll", later, { capture: true });
      removeEventListener("resize", later);
      clearInterval(timer);
      host.remove();
      delete window[KEY];
    };
    Object.defineProperty(window, KEY, { value: state, configurable: true, enumerable: false });
    return state;
  };

  const state = old ?? make();
  const before = state.ranges[state.current];
  const isNew = state.words !== words || action === "new";
  // The page can have changed since the last time, but going on must stay quick.
  const isStale = isNew || performance.now() - state.at > 1000 || state.ranges.some((range) => range.collapsed);
  if (isStale) {
    state.words = words;
    state.ranges = words ? search() : [];
    state.at = performance.now();
    // Stays where it was if that still fits, or goes on from what is on the screen.
    const from = before?.startContainer.isConnected ? before : null;
    state.current = state.ranges.findIndex((range) => from
      ? range.compareBoundaryPoints(Range.START_TO_START, from) >= 0
      : pdf ? !pdf.isAbove(range.startContainer) && (range.getBoundingClientRect().bottom > 0 || !range.getClientRects().length)
      : range.getBoundingClientRect().bottom > 0);
    if (state.current < 0 && state.ranges.length) state.current = 0;
  }
  const count = state.ranges.length;
  if (count && !isNew) {
    const step = action.startsWith("previous") ? count - 1 : 1;
    let next = (state.current + step) % count;
    if (action.endsWith("-hidden")) {
      // Skips those that show already. If all of them do, it is a normal step.
      let hidden = next;
      while (hidden !== state.current && isInView(state.ranges[hidden])) hidden = (hidden + step) % count;
      if (hidden !== state.current) next = hidden;
    }
    state.current = next;
  }

  const range = state.ranges[state.current];
  if (range) {
    pdf?.show(range.startContainer);
    const isClear = () => {
      const rect = range.getBoundingClientRect();
      // The bar covers the top.
      return rect.top >= 60 && rect.bottom <= innerHeight - 20 && rect.left >= 0 && rect.right <= innerWidth;
    };
    if (!isClear()) {
      range.startContainer.parentElement?.scrollIntoView({ block: "center", inline: "nearest", behavior: "instant" });
      const rect = range.getBoundingClientRect();
      if (rect.top < 60 || rect.bottom > innerHeight - 20) scrollBy({ top: rect.top - innerHeight / 2, behavior: "instant" });
    }
  }
  if (!state.host.isConnected) document.documentElement.append(state.host);
  state.seen = "";
  state.mark();
  return [state.current + 1, count];
}
