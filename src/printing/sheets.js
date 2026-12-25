// Splits the page into sheets of paper. Runs in the copy of the page as
// `(code)(width, height, hasBackgrounds)`, with the size of a sheet in the page's pixels, and answers
// with JSON: {wait} until the page has that width, {wider} with the width that it needs, or
// {sheets, words, links}. A sheet is where it starts and ends, a word [sheet, x, y, width, height,
// text], and a link the same with its address.
(width, height, hasBackgrounds) => {
  const root = document.documentElement, body = document.body ?? root;
  if (Math.abs(innerWidth - width) > 1.5) return JSON.stringify({ wait: innerWidth });

  if (!root.hasAttribute("data-sanderling-paper")) {
    root.setAttribute("data-sanderling-paper", "");
    const style = document.createElement("style");
    // Paper has no scroll bars, and nothing that moves or is cut off by the window.
    // Pages with a window over them often fix the rest in its place, so that it cannot scroll.
    style.textContent = `html, body { overflow: visible !important; position: static !important; scroll-behavior: auto !important; }
      *, *::before, *::after { animation: none !important; transition: none !important; }`;
    if (!hasBackgrounds) {
      style.textContent += `* { color-scheme: light !important; }
        *::before, *::after { background: none !important; }`;
    }
    (document.head ?? root).append(style);
  }
  const needed = Math.max(root.scrollWidth, body.scrollWidth);
  if (needed > width * 1.01 && !root.hasAttribute("data-sanderling-wide")) {
    root.setAttribute("data-sanderling-wide", "");
    return JSON.stringify({ wider: needed });
  }

  // Only now, because pages choose by their width. These would show in the middle of the text, or on top of it.
  for (const element of body.querySelectorAll("*")) {
    const { position } = getComputedStyle(element);
    if (position === "fixed") element.style.setProperty("position", "absolute", "important");
    if (position === "sticky") element.style.setProperty("position", "relative", "important");
  }

  const elements = [root, ...root.querySelectorAll("*")];
  if (!hasBackgrounds) {
    // Saves ink as other browsers do: no backgrounds, and text dark enough for white paper.
    const context = document.createElement("canvas").getContext("2d", { willReadFrequently: true });
    const known = new Map();
    const darker = (color) => {
      if (!known.has(color)) {
        context.clearRect(0, 0, 1, 1);
        context.fillStyle = color;
        context.fillRect(0, 0, 1, 1);
        const [red, green, blue, alpha] = context.getImageData(0, 0, 1, 1).data;
        const light = (red * 0.299 + green * 0.587 + blue * 0.114) / 255;
        const factor = 0.27 / light;
        known.set(color, alpha && light > 0.6
          ? `rgb(${[red, green, blue].map((part) => Math.round(part * factor)).join(" ")})` : null);
      }
      return known.get(color);
    };
    const changes = [];
    for (const element of elements) {
      const style = getComputedStyle(element);
      if (style.printColorAdjust === "exact") continue;
      const hasBack = style.backgroundImage !== "none" || !/^(transparent|rgba\(0, 0, 0, 0\))$/.test(style.backgroundColor);
      changes.push([element, hasBack, darker(style.color)]);
    }
    for (const [element, hasBack, color] of changes) {
      if (hasBack) {
        element.style.setProperty("background-color", "transparent", "important");
        element.style.setProperty("background-image", "none", "important");
      }
      if (color) element.style.setProperty("color", color, "important");
    }
    // Otherwise the engine can leave the old background where there is none now.
    root.style.setProperty("background-color", "white", "important");
  }

  scrollTo(0, 0);
  const whole = Math.max(root.scrollHeight, body.scrollHeight);
  // What must not be cut, as [top, bottom], and where a new sheet has to start.
  const parts = [], starts = [];
  const keep = (rect, extra = 0) => {
    if (rect.height > 0 && rect.width > 0 && rect.height < height) parts.push([rect.top, rect.bottom + extra]);
  };
  const isAvoided = (value) => value === "avoid" || value === "avoid-page";
  const isForced = (value) => /^(always|page|left|right)$/.test(value);
  const SOLID = /^(img|svg|canvas|video|input|button|select|textarea|iframe|object|tr)$/;
  for (const element of elements) {
    const style = getComputedStyle(element);
    if (style.display === "none" || style.display === "contents") continue;
    const isHeading = /^h[1-6]$/.test(element.localName) || isAvoided(style.breakAfter);
    const isSolid = SOLID.test(element.localName) || isAvoided(style.breakInside);
    const before = isForced(style.breakBefore), after = isForced(style.breakAfter);
    if (!(isHeading || isSolid || before || after)) continue;
    const rect = element.getBoundingClientRect();
    // Headings stay with the first lines of what they are for.
    if (isHeading) keep(rect, 48);
    else if (isSolid) keep(rect);
    if (before) starts.push(rect.top);
    if (after) starts.push(rect.bottom);
  }
  const words = [];
  const range = document.createRange();
  const read = (parent) => {
    for (let node = parent.firstChild; node; node = node.nextSibling) {
      if (node.nodeType === Node.ELEMENT_NODE) {
        if (/^(script|style|noscript|template|textarea|select|head)$/.test(node.localName)) continue;
        const style = getComputedStyle(node);
        if (style.display === "none") continue;
        if (node.shadowRoot) read(node.shadowRoot);
        read(node);
      } else if (node.nodeType === Node.TEXT_NODE && node.data.trim()) {
        if (getComputedStyle(node.parentElement ?? body).visibility !== "visible") continue;
        for (const { index, 0: word } of node.data.matchAll(/\S+/g)) {
          range.setStart(node, index);
          range.setEnd(node, index + word.length);
          const rects = range.getClientRects();
          for (const rect of rects) keep(rect);
          // A word over two lines is found on the first.
          if (rects[0]?.width > 0) words.push([rects[0], word]);
        }
      }
    }
  };
  read(root);
  parts.sort((one, other) => one[0] - other[0]);
  starts.sort((one, other) => one - other);

  const MOST = 2000;
  const sheets = [];
  let first = 0;
  for (let top = 0; top < whole - 1 && sheets.length < MOST; ) {
    let bottom = Math.min(top + height, whole);
    const forced = starts.find((start) => start > top + 1);
    if (forced < bottom) {
      bottom = forced;
    } else if (bottom < whole) {
      while (first < parts.length && parts[first][0] < top - height) first++;
      // The end moves up until it cuts nothing. If that leaves too little, it has to cut.
      let end = bottom;
      for (let isMoving = true; isMoving; ) {
        isMoving = false;
        for (let index = first; index < parts.length && parts[index][0] < end; index++) {
          if (parts[index][1] > end + 0.5 && parts[index][0] > top + 1) {
            end = parts[index][0];
            isMoving = true;
          }
        }
      }
      if (end > top + height * 0.2) bottom = end;
    }
    // In whole pixels, so that nothing shows twice.
    bottom = Math.max(Math.floor(bottom), Math.floor(top) + 1);
    sheets.push([top, bottom]);
    top = bottom;
  }
  if (!sheets.length) sheets.push([0, height]);
  // The last ones often have nothing but a margin on them.
  const used = parts.reduce((lowest, [, bottom]) => Math.max(lowest, bottom), 0);
  while (sheets.length > 1 && sheets.at(-1)[0] >= used && !hasBackgrounds) sheets.pop();

  const place = (rect) => {
    const middle = (rect.top + rect.bottom) / 2;
    let low = 0, high = sheets.length - 1;
    while (low < high) {
      const index = (low + high + 1) >> 1;
      if (sheets[index][0] <= middle) low = index;
      else high = index - 1;
    }
    return [low, rect.left, rect.top - sheets[low][0], rect.width, rect.height];
  };
  const links = [];
  for (const link of document.querySelectorAll("a[href]")) {
    if (!/^(https?|mailto):$/.test(link.protocol)) continue;
    for (const rect of link.getClientRects()) {
      if (rect.width > 0 && rect.height > 0) links.push([...place(rect), link.href]);
    }
  }

  // Room to scroll the last sheet to the top.
  const room = document.createElement("div");
  room.style.cssText = `all: initial !important; position: absolute !important; left: 0 !important; top: ${whole + height}px !important; width: 1px !important; height: 1px !important;`;
  body.append(room);
  const isPositioned = room.offsetParent && room.offsetParent !== body;
  if (room.getBoundingClientRect().top < sheets.at(-1)[0] + height || isPositioned) root.style.setProperty("padding-bottom", `${2 * height}px`, "important");
  return JSON.stringify({ sheets, words: words.map(([rect, word]) => [...place(rect), word]), links });
}
