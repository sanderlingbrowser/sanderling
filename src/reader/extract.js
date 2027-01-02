// Takes the story out of a page, for the reader. Runs in the page as `(code)()` and answers with the
// story as JSON, or with null if there is none. What it answers is checked in `mod.rs`: the page can
// change everything that is used here, but only to spoil its own story.
() => {
  const LEAST_LETTERS = 400;
  const SKIPPED = new Set(["SCRIPT", "STYLE", "TEMPLATE", "NAV", "FORM", "BUTTON", "INPUT", "SELECT", "TEXTAREA",
    "OBJECT", "EMBED", "CANVAS", "AUDIO", "VIDEO", "DIALOG", "MENU", "LINK", "META", "svg", "NOSCRIPT", "FOOTER"]);
  const SKIPPED_ROLES = new Set(["navigation", "complementary", "dialog", "alertdialog", "search", "menu", "menubar",
    "toolbar", "banner", "contentinfo", "button", "tablist"]);
  // Parts of names that say that something is not the story itself.
  const ASIDE = /(^|[-_ ])(ad|ads|advert\w*|adslot|sponsor\w*|promo\w*|related|recommend\w*|recirc\w*|newsletter\w*|signup|subscribe\w*|subscription|share|sharing|sharebar|social\w*|comments?|disqus\w*|sidebar|side-bar|toolbar|breadcrumbs?|pagination|pager|paywall|outbrain|taboola|\w*cookies?\w*|consent\w*|gdpr\w*|popup|modal|overlay|read-?more|more-?(stories|from|on)|most-?(read|popular)|trending|tags?|taglist|byline|author-?bio|navbox|editsection|mw-editsection|reference-?list|reflist|toc|infobox|hatnote|metadata|noprint|catlinks|sr-only|visually-?hidden|screen-reader\w*|skip-?link|print-only)([-_ ]|$)/;
  const text = (node) => (node?.textContent ?? "").replace(/\s+/g, " ").trim();
  const nameOf = (element) => {
    const name = typeof element.className === "string" ? element.className : "";
    return `${name} ${element.id}`.replace(/([a-z])([A-Z])/g, "$1-$2").replace(/__|--/g, "-").toLowerCase();
  };
  const meta = (...names) => {
    for (const name of names) {
      const found = document.querySelector(`meta[property="${name}" i], meta[name="${name}" i], meta[itemprop="${name}" i]`);
      const content = (found?.getAttribute("content") ?? "").replace(/\s+/g, " ").trim();
      if (content) return content;
    }
    return "";
  };
  const styles = new Map();
  const styleOf = (element) => {
    let style = styles.get(element);
    if (!style) {
      const { display, visibility } = getComputedStyle(element);
      styles.set(element, style = { display, isHidden: display === "none" || visibility === "hidden" });
    }
    return style;
  };
  const linked = (element) => {
    let length = 0;
    for (const link of element.querySelectorAll("a[href]")) length += text(link).length;
    return length / Math.max(text(element).length, 1);
  };

  const isSkipped = (element) => {
    if (SKIPPED.has(element.nodeName) || SKIPPED_ROLES.has(element.getAttribute("role"))) return true;
    if (element.getAttribute("aria-hidden") === "true" && !element.querySelector("img")) return true;
    return element.hidden || styleOf(element).isHidden;
  };

  // Where most of the writing is: from the top down, for as long as one child has nearly all of it.
  const lengths = new Map();
  let whole = 0;
  const boxes = 'div, section, li, dd, article, main, [role="main"]';
  for (const paragraph of [document.body, ...document.body?.querySelectorAll(`p, pre, blockquote, ${boxes}`) ?? []].filter(Boolean)) {
    const isBox = paragraph === document.body || paragraph.matches(boxes);
    let length = 0;
    if (isBox) {
      // Some sites have their paragraphs in these, or only line breaks between them.
      for (const node of paragraph.childNodes) if (node.nodeType === Node.TEXT_NODE) length += node.data.trim().length;
    } else {
      length = text(paragraph).length;
    }
    if (length < (isBox ? 80 : 40) || paragraph.closest("nav, footer, aside, form, [role=complementary], [role=dialog]")) continue;
    if (/\bcomments?\b|\bdisqus\b/.test(nameOf(paragraph)) || paragraph.parentElement?.closest("p, pre, blockquote")) continue;
    if (linked(paragraph) > 0.5 || styleOf(paragraph).isHidden) continue;
    whole += length;
    for (let box = paragraph; box; box = box.parentElement) lengths.set(box, (lengths.get(box) ?? 0) + length);
  }
  if (whole < LEAST_LETTERS) return null;
  let root = document.body;
  // What the page itself calls its story, if that is not only the start of a list of them.
  const marked = [...document.querySelectorAll('[itemprop~="articleBody"], article, [role="article"], main, [role="main"]')]
    .map((element) => [element, lengths.get(element) ?? 0]).sort((a, b) => b[1] - a[1]);
  if (marked[0]?.[1] > whole * 0.4 && marked[0][1] >= LEAST_LETTERS) root = marked[0][0];
  const least = lengths.get(root) * 0.8;
  for (;;) {
    const next = [...root.children].find((child) => (lengths.get(child) ?? 0) >= Math.max(least, lengths.get(root) * 0.85));
    if (!next || /^(P|PRE|BLOCKQUOTE|UL|OL|LI)$/.test(next.nodeName)) break;
    root = next;
  }
  const total = text(root).length;

  // What belongs around the story rather than into it.
  const isAside = (element) => {
    if (element.nodeName === "ASIDE") return true;
    const isList = element.nodeName === "UL" || element.nodeName === "OL" || element.nodeName === "DIV" || element.nodeName === "SECTION";
    const length = text(element).length;
    if (ASIDE.test(nameOf(element)) && length < total * 0.25) return true;
    return isList && length < total * 0.25 && !element.querySelector("figure, table") && linked(element) > 0.7 && element.querySelectorAll("a[href]").length > 1;
  };

  const address = (value) => {
    if (!value) return "";
    try {
      const url = new URL(value, document.baseURI);
      return /^(https?|data):$/.test(url.protocol) ? url.href : "";
    } catch {
      return "";
    }
  };
  // The one of a `srcset` that is wide enough for a book, but not wider than necessary.
  const fromSet = (set) => {
    const all = [...String(set ?? "").matchAll(/(\S+[^\s,])(?:\s+([\d.]+)([wx]))?\s*(?:,|$)/g)]
      .map(([, url, size, unit]) => ({ url, width: Number(size ?? 1) * (unit === "w" ? 1 : 800) }))
      .sort((a, b) => a.width - b.width);
    return (all.find(({ width }) => width >= 1200) ?? all.at(-1))?.url;
  };
  const seen = new Set();
  const picture = (image) => {
    const box = image.getBoundingClientRect();
    const width = image.naturalWidth || Number(image.getAttribute("width")) || box.width;
    const height = image.naturalHeight || Number(image.getAttribute("height")) || box.height;
    const sources = [...(image.closest("picture")?.querySelectorAll("source") ?? [])];
    const isThere = image.complete && image.naturalWidth > 1;
    const source = [
      isThere && image.currentSrc,
      fromSet(image.getAttribute("srcset") || image.dataset.srcset || image.dataset.lazySrcset),
      image.dataset.src, image.dataset.lazySrc, image.dataset.original,
      ...sources.map((source) => fromSet(source.getAttribute("srcset") || source.dataset.srcset)),
      image.getAttribute("src"),
    ].filter(Boolean).map(address).find((url) => url && !/^data:image\/(gif|svg)/.test(url));
    // Small ones are signs and the faces of authors.
    const isSmall = (isThere || width > 1) && (width < 130 || height < 70 || (box.width > 0 && box.width < 90));
    if (!source || isSmall || seen.has(source.split("?")[0])) return null;
    seen.add(source.split("?")[0]);
    return { src: source, alt: (image.alt ?? "").trim(), ...(width > 1 && height > 1 && { width: Math.round(width), height: Math.round(height) }) };
  };

  const MARKS = { B: "b", STRONG: "b", I: "i", EM: "i", CITE: "i", DFN: "i", VAR: "i", CODE: "c", KBD: "c", SAMP: "c", TT: "c", SUP: "sup", SUB: "sub", S: "s", DEL: "s", STRIKE: "s" };
  const BLOCKS = new Set(["P", "DIV", "SECTION", "ARTICLE", "MAIN", "HEADER", "H1", "H2", "H3", "H4", "H5", "H6", "UL", "OL", "DL", "DT", "DD", "LI",
    "BLOCKQUOTE", "PRE", "FIGURE", "TABLE", "HR", "IFRAME", "DETAILS", "SUMMARY", "ADDRESS", "PICTURE", "IMG"]);

  // Collects the blocks of a part of the page. What stands in a line goes into `line` until a block
  // ends it.
  const collect = (from, isStart) => {
    const blocks = [];
    let line = [];
    const flush = () => {
      const spans = trim(line);
      line = [];
      if (spans.length) blocks.push({ type: "text", spans });
    };
    const inline = (node, marks) => {
      for (const child of node.childNodes) {
        if (child.nodeType === Node.TEXT_NODE) {
          const data = child.data.replace(/[\s\u200b]+/g, (space) => /^\u00a0+$/.test(space) ? "\u00a0" : " ");
          if (data) line.push({ text: data, ...marks });
          continue;
        }
        if (child.nodeType !== Node.ELEMENT_NODE) continue;
        const name = child.nodeName;
        if (name === "BR") {
          line.push({ text: "\n", ...marks });
          continue;
        }
        if (name === "math" || name === "MATH") {
          const words = child.getAttribute("alttext") || text(child);
          if (words) line.push({ text: words, ...marks, i: true });
          continue;
        }
        if (isSkipped(child) || isAside(child)) continue;
        const { display } = styleOf(child);
        const isBlock = BLOCKS.has(name) || !(display.startsWith("inline") || display === "contents");
        // A heading or a cell of ours has no blocks in it.
        if (isBlock && !marks.isFlat) {
          flush();
          block(child);
          continue;
        }
        const next = { ...marks };
        if (MARKS[name]) next[MARKS[name]] = true;
        if (name === "A") {
          const href = child.getAttribute("href");
          // Within the page it would lead nowhere here.
          if (href && !href.startsWith("#")) next.href = address(href) || undefined;
        }
        if (isBlock) line.push({ text: " " });
        inline(child, next);
        if (isBlock) line.push({ text: " " });
      }
    };
    const flat = (element) => {
      const kept = line;
      line = [];
      inline(element, { isFlat: true });
      const spans = trim(line);
      line = kept;
      return spans;
    };
    const block = (element) => {
      const name = element.nodeName;
      if (/^H[1-6]$/.test(name)) {
        const spans = flat(element).map(({ b, ...span }) => span);
        if (spans.length) blocks.push({ type: "heading", level: Math.max(2, Math.min(Number(name[1]), 4)), spans });
      } else if (name === "PRE") {
        const code = element.innerText.replace(/\s+$/, "");
        if (code) blocks.push({ type: "code", text: code });
      } else if (name === "BLOCKQUOTE") {
        const inner = collect(element);
        if (inner.length) blocks.push({ type: "quote", blocks: inner });
      } else if (name === "UL" || name === "OL") {
        const items = [...element.children].filter((item) => !isSkipped(item) && !isAside(item)).map((item) => collect(item)).filter((item) => item.length);
        if (items.length) blocks.push({ type: "list", ordered: name === "OL", start: name === "OL" ? element.start || 1 : 1, items });
      } else if (name === "FIGURE") {
        figure(element);
      } else if (name === "IMG") {
        const found = picture(element);
        if (found) blocks.push({ type: "picture", ...found, caption: [] });
      } else if (name === "TABLE") {
        table(element);
      } else if (name === "HR") {
        if (blocks.length && blocks.at(-1).type !== "rule") blocks.push({ type: "rule" });
      } else if (name === "IFRAME") {
        embed(element);
      } else {
        inline(element, {});
        flush();
      }
    };
    const figure = (element) => {
      const captionElement = element.querySelector("figcaption");
      const caption = captionElement ? flat(captionElement) : [];
      const pictures = [...element.querySelectorAll("img")].map(picture).filter(Boolean);
      pictures.forEach((found, index) => {
        blocks.push({ type: "picture", ...found, caption: index === pictures.length - 1 ? caption : [] });
      });
      if (pictures.length) return;
      // Others have a quote, a table or code in them.
      for (const child of element.querySelectorAll("blockquote, pre, table, iframe")) {
        if (!child.parentElement.closest("blockquote, pre, table")) block(child);
      }
    };
    const table = (element) => {
      const rows = [...element.rows].filter((row) => !isSkipped(row));
      const width = Math.max(0, ...rows.map((row) => row.cells.length));
      // Old pages are put together with tables.
      if (rows.length < 2 || width < 2 || element.querySelector("table, p + p, h1, h2, h3, article") || element.getAttribute("role") === "presentation") {
        for (const row of rows) for (const cell of row.cells) {
          inline(cell, {});
          flush();
        }
        return;
      }
      const cells = rows.slice(0, 200).map((row) => [...row.cells].slice(0, 12).map((cell) => ({
        head: cell.nodeName === "TH", span: Math.min(cell.colSpan || 1, 12), spans: flat(cell),
      })));
      const caption = element.caption ? flat(element.caption) : [];
      blocks.push({ type: "table", caption, rows: cells });
    };
    const embed = (element) => {
      const url = address(element.getAttribute("src") || element.dataset.src || "");
      if (!url) return;
      const { hostname, pathname } = new URL(url);
      const film = /(^|\.)youtube(-nocookie)?\.com$/.test(hostname) && pathname.match(/^\/embed\/([\w-]{11})/)?.[1];
      const vimeo = hostname === "player.vimeo.com" && pathname.match(/^\/video\/(\d+)/)?.[1];
      if (film) blocks.push({ type: "film", href: `https://www.youtube.com/watch?v=${film}`, title: element.title || "Video on YouTube" });
      else if (vimeo) blocks.push({ type: "film", href: `https://vimeo.com/${vimeo}`, title: element.title || "Video on Vimeo" });
    };
    if (isStart && BLOCKS.has(from.nodeName) && /^(PRE|TABLE|BLOCKQUOTE)$/.test(from.nodeName)) block(from);
    else inline(from, {});
    flush();
    return blocks;
  };

  // Puts pieces that look the same together, and takes off the spaces at the ends. Two line breaks in
  // a row stay, as they separate paragraphs.
  const trim = (pieces) => {
    const spans = [];
    for (const { isFlat, ...piece } of pieces) {
      const last = spans.at(-1);
      const isSame = last && ["b", "i", "c", "s", "sup", "sub", "href"].every((mark) => last[mark] === piece[mark]);
      if (isSame) last.text += piece.text;
      else spans.push(piece);
    }
    let end = " ";
    for (const span of spans) {
      span.text = span.text.replace(/ +/g, " ").replace(/ ?\n ?/g, "\n");
      if (/\s$/.test(end)) span.text = span.text.replace(/^ /, "");
      if (span.text) end = span.text;
    }
    while (spans.length && !spans[0].text.trim()) spans.shift();
    while (spans.length && !spans.at(-1).text.trim()) spans.pop();
    if (!spans.length) return [];
    spans[0].text = spans[0].text.trimStart();
    spans.at(-1).text = spans.at(-1).text.trimEnd();
    return spans.filter((span) => span.text);
  };
  // Where a page only has line breaks between its paragraphs.
  const split = (block) => {
    if (block.type !== "text" || !block.spans.some((span) => span.text.includes("\n\n"))) return [block];
    const parts = [[]];
    for (const span of block.spans) {
      span.text.split(/\n{2,}/).forEach((piece, index) => {
        if (index) parts.push([]);
        if (piece) parts.at(-1).push({ ...span, text: piece });
      });
    }
    return parts.map(trim).filter((spans) => spans.length).map((spans) => ({ type: "text", spans }));
  };

  const plain = (block) => (block.spans ?? []).map((span) => span.text).join("").replace(/\s+/g, " ").trim();
  const same = (one, other) => {
    const simple = (words) => words.toLowerCase().replace(/[^\p{L}\p{N}]+/gu, "");
    return simple(one) !== "" && simple(one) === simple(other);
  };

  // JSON-LD, which most news sites have.
  let data = {};
  for (const script of document.querySelectorAll('script[type="application/ld+json"]')) {
    try {
      const json = JSON.parse(script.textContent);
      const all = [json, ...(Array.isArray(json) ? json : []), ...(json["@graph"] ?? [])].flat();
      const found = all.find((item) => /Article|BlogPosting|Report/.test(String(item?.["@type"])));
      if (found) {
        data = found;
        break;
      }
    } catch {}
  }

  const documentTitle = document.title.replace(/\s+/g, " ").trim();
  const headings = [...document.querySelectorAll("h1")].filter((heading) => !styleOf(heading).isHidden).map(text).filter(Boolean);
  const shortTitle = documentTitle.replace(/\s+[|\-–—·:»]\s+[^|\-–—·:»]{1,40}$/, "");
  const siteName = meta("og:site_name", "application-name");
  // The name of the site can be a heading as well, and is in the title of every page.
  const isTitle = (heading) => heading.length > 3 && !same(heading, siteName) && heading.length >= shortTitle.length * 0.4;
  const title = headings.find((heading) => isTitle(heading) && documentTitle.toLowerCase().includes(heading.toLowerCase()))
    ?? (headings.length === 1 && isTitle(headings[0]) ? headings[0] : undefined) ?? (meta("og:title", "twitter:title") || shortTitle || documentTitle);

  let blocks = collect(root, true).flatMap(split);
  // The title is set apart, and so is what came before it.
  const heading = blocks.slice(0, 12).findIndex((block) => block.type === "heading" && same(plain(block), title));
  if (heading >= 0) blocks.splice(heading, 1);
  while (["rule", "heading"].includes(blocks.at(-1)?.type)) blocks.pop();
  while (blocks[0]?.type === "rule") blocks.shift();

  // Often the first picture stands between the title and the box with the text.
  if (!blocks.slice(0, 4).some((block) => block.type === "picture")) {
    const isBefore = (one, other) => Boolean(one.compareDocumentPosition(other) & Node.DOCUMENT_POSITION_FOLLOWING);
    const top = [...document.querySelectorAll("h1")].find((element) => same(text(element), title));
    const around = root.parentElement?.closest('article, main, [role="main"]');
    const isLeading = (image) => {
      if (root.contains(image) || !isBefore(image, root) || !((top && isBefore(top, image)) || around?.contains(image))) return false;
      for (let box = image; box && !box.contains(root); box = box.parentElement) if (isSkipped(box) || isAside(box) || linked(box) > 0.7) return false;
      const { width, height } = image.getBoundingClientRect();
      return Math.max(width, image.naturalWidth) >= 300 && Math.max(height, image.naturalHeight) >= 150;
    };
    const image = [...document.images].find(isLeading);
    const found = image && picture(image);
    if (found) {
      const words = text(image.closest("figure")?.querySelector("figcaption"));
      blocks.unshift({ type: "picture", ...found, caption: words ? [{ text: words }] : [] });
    }
  }

  const names = (value) => [value].flat().map((author) => typeof author === "string" ? author : author?.name).flat().filter((name) => typeof name === "string" && !/^https?:/.test(name));
  // Without the date and the account that often come after it.
  const onlyName = (words) => words.replace(/^(written )?by:?\s+/i, "").replace(/[\s,|]+(on\s+)?(@|\S*\d|(mon|tues|wednes|thurs|fri|satur|sun)day\b|(jan|feb|mar|apr|may|jun|jul|aug|sep|oct|nov|dec)[a-z]*\.? \d).*$/i, "").slice(0, 120);
  let author = onlyName(names(data.author).join(", ") || [meta("author", "article:author", "parsely-author", "byl", "sailthru.author")].find((name) => !/^https?:/.test(name))
    || text(document.querySelector('[rel~="author"], [itemprop~="author"], .byline, .author-name')));
  // The story can begin with a line that says the same.
  const isByline = (block) => {
    const words = block.type === "text" ? plain(block) : "";
    const isBy = /^(written )?by:?\s/i.test(words);
    const name = words.replace(/^(written )?by:?\s+/i, "");
    if (!words || words.length > 160 || /[.!?]$/.test(words)) return false;
    if (!author) return isBy && /^\p{Lu}/u.test(name) && name.length < 80;
    const rest = name.slice(author.length).trim();
    return name.toLowerCase().startsWith(author.toLowerCase()) && (rest === "" || (rest.length < 70 && (isBy || /^([,|·•–—-]\s*)?\S*\s?\d/.test(rest))));
  };
  const byline = blocks.slice(0, 5).findIndex(isByline);
  if (byline >= 0) {
    author ||= onlyName(plain(blocks[byline]));
    blocks.splice(byline, 1);
  }
  const firstText = plain(blocks.find((block) => block.type === "text") ?? {});
  let summary = meta("og:description", "description", "twitter:description");
  const isStart = summary.endsWith("…") || summary.endsWith("...") || firstText.slice(0, 40).toLowerCase() === summary.slice(0, 40).toLowerCase();
  if (isStart || summary.length < 40 || summary.length > 320 || same(summary, title)) summary = "";
  // It stands at the start of some stories too.
  blocks = blocks.filter((block, index) => !(index < 3 && summary && same(plain(block), summary)));
  const published = data.datePublished || meta("article:published_time", "datePublished", "date", "parsely-pub-date", "sailthru.date")
    || document.querySelector("time[datetime]")?.getAttribute("datetime") || "";
  const cover = address(meta("og:image:secure_url", "og:image", "twitter:image"));
  const isCoverThere = blocks.slice(0, 4).some((block) => block.type === "picture") || seen.has(cover.split("?")[0]);

  // Some pages in Arabic or Hebrew only align their text, so the letters say more than the styles.
  const letters = blocks.slice(0, 20).map(plain).join("");
  const fromTheRight = letters.match(/[\p{Script=Arabic}\p{Script=Hebrew}\p{Script=Syriac}\p{Script=Thaana}]/gu)?.length ?? 0;
  const isRightToLeft = fromTheRight > letters.match(/\p{L}/gu)?.length / 2;

  return JSON.stringify({
    title,
    summary,
    author,
    site: siteName || (typeof data.publisher?.name === "string" && data.publisher.name) || location.hostname.replace(/^www\./, ""),
    published: String(published).slice(0, 40),
    language: (document.documentElement.lang || "").slice(0, 35),
    is_right_to_left: isRightToLeft,
    cover: isCoverThere || /logo|default|placeholder|icon/i.test(cover) ? "" : cover,
    blocks,
  });
}
