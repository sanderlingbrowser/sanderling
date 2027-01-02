"use strict";

const SITE = "https://sanderlingbrowser.com";
const NOTES = "https://github.com/sanderlingbrowser/sanderling/releases/tag/v";

/** Lines on a field of 24 by 24, for each kind of news. */
const DRAWINGS = {
  speed: "M13 3L5 14h6l-1 7 8-11h-6z",
  look: "M12 4l1.8 5.2L19 11l-5.2 1.8L12 18l-1.8-5.2L5 11l5.2-1.8zM19 17v4M17 19h4",
  search: "M10.5 4a6.5 6.5 0 1 0 0 13a6.5 6.5 0 1 0 0-13zM15.5 15.5L20 20",
  privacy: "M12 3l7 3v5c0 5-3 8-7 10c-4-2-7-5-7-10V6zM9 12l2 2l4-4",
  web: "M12 3a9 9 0 1 0 0 18a9 9 0 1 0 0-18zM3 12h18M12 3c5 5 5 13 0 18M12 3c-5 5-5 13 0 18",
  extensions: "M4 9h4a2.5 2.5 0 1 1 5 0h4v4a2.5 2.5 0 1 1 0 5v3H4z",
  calls: "M3 7h12v10H3zM15 11l6-3v8l-6-3",
  tabs: "M3 19V7h7l2 3h9v9zM13 7h5",
  system: "M5 5h14v10H5zM2 19h20",
  repair: "M14 7a4 4 0 0 1 5-3l-2 3l2 2l3-2a4 4 0 0 1-5 5L9 20a2 2 0 0 1-3-3l8-8z",
};

const byId = (id) => document.getElementById(id);

function make(tag, properties = {}, ...children) {
  const element = Object.assign(document.createElement(tag), properties);
  element.append(...children);
  return element;
}

function drawing(kind) {
  const names = "http://www.w3.org/2000/svg";
  const svg = document.createElementNS(names, "svg");
  svg.setAttribute("viewBox", "0 0 24 24");
  svg.setAttribute("aria-hidden", "true");
  const path = document.createElementNS(names, "path");
  path.setAttribute("d", DRAWINGS[kind] ?? DRAWINGS.look);
  svg.append(path);
  return svg;
}

/** "0.1.0-preview.30" and "0.2.0" as people say them. */
const spoken = (version) => version.replace(/^.*-preview\./, "Preview ").replace(/^(\d+\.\d+)\.0$/, "Sanderling $1");

function version(note, hasTitle) {
  const items = note.items.map(([kind, title, text]) =>
    make("li", {}, drawing(kind), make("div", {}, make("h3", {}, title), make("p", {}, text))));
  const all = make("a", { href: NOTES + note.version, target: "_blank", rel: "noopener noreferrer" },
    `Full notes of ${spoken(note.version)}`);
  const section = make("section", { className: "version" }, make("ul", { className: "items" }, ...items), all);
  if (hasTitle) section.prepend(make("h2", {}, `${note.title} `, make("span", {}, spoken(note.version))));
  return section;
}

function share(note) {
  const blurb = byId("blurb");
  blurb.value = `🐦 just updated Sanderling... ${note.share}\n\nA quick little browser, 100% Rust: ${SITE}`;
  const link = () => {
    const text = encodeURIComponent(blurb.value);
    byId("x").href = `https://x.com/intent/post?text=${text}`;
    byId("bluesky").href = `https://bsky.app/intent/compose?text=${text}`;
  };
  const fit = () => {
    blurb.style.height = "auto";
    blurb.style.height = `${blurb.scrollHeight + 2}px`;
  };
  blurb.addEventListener("input", () => {
    link();
    fit();
  });
  link();
  fit();
  addEventListener("resize", fit);
  document.fonts?.ready.then(fit);

  const copy = byId("copy");
  let timer = 0;
  copy.addEventListener("click", async () => {
    let answer = "Copied!";
    try {
      await navigator.clipboard.writeText(blurb.value);
      hop();
    } catch {
      blurb.select();
      answer = "Press Ctrl+C";
    }
    copy.textContent = byId("said").textContent = answer;
    clearTimeout(timer);
    timer = setTimeout(() => (copy.textContent = "Copy"), 2500);
  });
}

function hop() {
  const bird = byId("bird");
  bird.classList.remove("hop");
  // Starts the animation again.
  void bird.offsetWidth;
  bird.classList.add("hop");
}

async function show() {
  const notes = await (await fetch("/notes.json")).json();
  const asked = Number(new URLSearchParams(location.search).get("new"));
  const count = Math.min(Math.max(asked || 1, 1), notes.length);
  byId("version").textContent = `${spoken(notes[0].version).replace(/^Preview/, "Sanderling Preview")} is here`;
  byId("headline").textContent = notes[0].title;
  byId("news").append(version(notes[0], false));
  // Those between the version that was here before and this one.
  byId("skipped").append(...notes.slice(1, count).map((note) => version(note, true)));
  const earlier = notes.slice(count);
  if (earlier.length) {
    const summary = make("summary", {}, "Earlier versions");
    byId("earlier").append(make("details", {}, summary, ...earlier.map((note) => version(note, true))));
  }
  share(notes[0]);
  document.title = `What's new in Sanderling: ${notes[0].title}`;
  byId("bird").addEventListener("click", hop);
}

show();
