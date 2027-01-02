// One question, and what follows from the answer. The sentence is understood here, by the small
// model in model.js, and never leaves the page: the browser only hears which settings to change.
"use strict";

const byId = (id) => document.getElementById(id);

const EXAMPLES = [
  "I get distracted easily",
  "I always have a hundred tabs open",
  "I don't want to be tracked",
  "My eyes get tired",
];

/**
 * What can be set up, in the order in which it is shown. `set` are names and values of settings as
 * in settings_page.rs. One that the browser does not have, as it is not in its answer, is left out.
 * `on` is false where it has a price, so that the user has to want it.
 */
const SETUPS = [
  { for: ["dark"], not: ["light"], title: "Dark colors", text: "For Sanderling, and for sites that have them.", set: { appearance: "dark" } },
  { for: ["light"], not: ["dark"], title: "Light colors", text: "For Sanderling, and for sites that have them.", set: { appearance: "light" } },
  { for: ["large"], title: "Bigger text and buttons", text: "On websites and in Sanderling itself.", set: { zoom: 1.25, interface_size: 1.25 } },
  { for: ["tabs"], title: "Tabs in a list at the side", text: "You can read their names, however many there are.", set: { vertical_tabs: true } },
  { for: ["resume", "tabs"], title: "Open where you left off", text: "Your tabs come back the next time you start.", set: { reopen_tabs: true } },
  { for: ["quiet", "focus"], title: "Sites can't ask to send notifications", text: "They don't even get to show the question.", set: { notification_questions: false } },
  { for: ["calm_page"], title: "No bookmarks bar", text: "One row less. The settings bring it back.", set: { bookmarks_bar: false } },
  { for: ["lean"], title: "Tabs rest sooner", text: "After 3 minutes unused, a tab gives its memory back.", set: { sleep_after_minutes: 3 } },
  { for: ["private"], title: "Sites can't ask where you are", text: "They don't even get to show the question.", set: { location_questions: false } },
  { for: ["private"], title: "Don't count me as a user", text: "Turns off our own daily report, which has no name or ID in it.", set: { usage_report: false } },
  { for: ["private"], on: false, title: "Keep no history", text: "The address bar then can't suggest pages you have been to.", set: { keep_history: false } },
  { for: ["mail"], on: false, title: "Keep Gmail ready", text: "Opens at once, but takes memory all the time.", set: { gmail_ahead: true } },
];

/** Wishes that nothing in Sanderling answers yet, as they are told. */
const MISSING = { fun: "a more playful look" };

/** What needs no setting, only to be known. */
const TIPS = {
  focus: "To stay on task, choose Homework and focus mode in the menu. It asks when a page doesn't seem to fit what you work on.",
  reading: "Press F9 on a long article. Read Mode opens it like a book, and can read it to you.",
  listen: "Read Mode reads stories aloud: press F9 on a long article, then the loudspeaker. For a few lines, select them, right-click and choose Read aloud. The first time, that gets a voice, if you agree.",
};

/** Where each wish is at home, the first one that fits. */
const PLACES = [["dark", "night"], ["focus", "meadow"], ["quiet", "lake"], ["reading", "lake"], ["calm_page", "lake"], ["fun", "meadow"]];

const SEARCH_WORDS = /\b(?:search\w*(?: \w+)? (?:with|on|in|using|through)|(?:use|prefer|want|like)) (duckduckgo|google|bing|ecosia|startpage|brave)( search| for search\w*| to search)?\b/i;

// Understanding

/** The same is in tools/welcome/train.py. */
function wordsIn(text) {
  const plain = text.toLowerCase().replaceAll("’", "'").replaceAll("pop ups", "popups").replaceAll("pop-ups", "popups");
  return (plain.match(/[a-z0-9]+(?:'[a-z]+)?/g) ?? []).slice(0, 80);
}

/** FNV-1a. The same is in train.py. */
function place(text, size) {
  let value = 0x811c9dc5;
  // All of it is ASCII.
  for (let at = 0; at < text.length; at++) value = Math.imul(value ^ text.charCodeAt(at), 0x01000193) >>> 0;
  return (value ^ (value >>> 13)) & (size - 1);
}

/** Returns what the text is about, by name, each with the words that have said so. */
function understand(text) {
  const { names, scale, bias, sure } = MODEL;
  MODEL.numbers ??= Int8Array.from(atob(MODEL.weights), (letter) => letter.charCodeAt(0));
  const size = MODEL.numbers.length / names.length;
  const words = wordsIn(text);
  // Each part of the text counts once, for the words that it is made of.
  const parts = new Map();
  words.forEach((word, at) => {
    const add = (part, ...from) => parts.has(part) || parts.set(part, from);
    add(place(word, size), at);
    if (word.length > 5) add(place(`^${word.slice(0, 5)}`, size), at);
    for (const distance of [1, 2]) {
      if (at >= distance) add(place(`${words[at - distance]} ${distance} ${word}`, size), at - distance, at);
    }
  });
  const found = {};
  names.forEach((name, index) => {
    let score = bias[index];
    const shares = words.map(() => 0);
    for (const [part, from] of parts) {
      const weight = MODEL.numbers[part * names.length + index] * scale;
      score += weight;
      for (const at of from) shares[at] += weight / from.length;
    }
    if (score > sure) found[name] = reason(words, shares);
  });
  return found;
}

/** The few words around the one that has said the most. */
function reason(words, shares) {
  let from = shares.indexOf(Math.max(...shares));
  let to = from;
  const best = from;
  while (to - from < 4) {
    const left = from > 0 && shares[from - 1] > shares[best] * .15;
    const right = to + 1 < words.length && shares[to + 1] > shares[best] * .15;
    if (right && (!left || shares[to + 1] >= shares[from - 1])) to++;
    else if (left) from--;
    else break;
  }
  return words.slice(from, to + 1).join(" ");
}

// The browser

/** Asks the browser, and returns its answer: what is now set. */
let ask = async (question) => {
  const answer = await (await fetch(`/_ask?${encodeURIComponent(JSON.stringify(question))}`)).json();
  if (answer.error) throw new Error(answer.error);
  return answer;
};

/** What was set before the page has changed anything, and now. */
let before;
let now;

async function change(name, value) {
  if (now[name] !== value) now = await ask({ set: { [name]: value } });
}

/** One after the other, in the order of the clicks. */
let queue = Promise.resolve();
function enqueue(work) {
  queue = queue.then(work).catch((error) => {
    byId("problem").textContent = `That didn't work: ${error.message}`;
  });
  return queue;
}

// The page

function make(tag, properties = {}, ...children) {
  const element = Object.assign(document.createElement(tag), properties);
  element.append(...children);
  return element;
}

const exists = (setup) => Object.keys(setup.set).every((name) => before[name] !== undefined && before[name] !== null || name === "appearance");
const isSet = (setup) => Object.entries(setup.set).every(([name, value]) => before[name] === value);

function searchWish(text) {
  const [all, engine, suffix] = text.match(SEARCH_WORDS) ?? [];
  // "I use Google" can be about anything of theirs.
  if (!engine || (/^(google|brave)$/i.test(engine) && !suffix && !/^search/i.test(all))) return;
  if (/\b(not|never|n't|no longer)\W+(?:\w+\W+)?$/i.test(text.slice(0, text.indexOf(all)))) return;
  const known = before.engines?.find(({ name }) => name.toLowerCase().startsWith(engine.toLowerCase()));
  if (!known) return;
  return { title: `Search with ${known.name}`, text: "For words typed in the address bar.", set: { search: known.address ?? null }, why: all };
}

function row(setup, why) {
  const isOn = setup.on !== false;
  const box = make("input", { type: "checkbox", checked: isOn });
  const use = (on) => enqueue(async () => {
    for (const [name, value] of Object.entries(setup.set)) await change(name, on ? value : before[name]);
  });
  box.addEventListener("change", () => use(box.checked));
  if (isOn) use(true);
  box.title = why ? `Because you said "${why}"` : "";
  return make("li", {}, make("label", {}, make("div", {}, make("b", {}, setup.title), make("span", {}, setup.text)), box));
}

const list = (words) => (words.length < 2 ? words.join("") : `${words.slice(0, -1).join(", ")} or ${words.at(-1)}`);

function answer(text) {
  const found = understand(text);
  const isWanted = (setup) => setup.for.some((name) => name in found) && !setup.not?.some((name) => name in found);
  const setups = SETUPS.filter((setup) => exists(setup) && isWanted(setup) && !isSet(setup));
  const search = searchWish(text);
  if (search && !isSet(search)) setups.unshift(search);
  const rows = setups.map((setup) => row(setup, setup.why ?? found[setup.for.find((name) => name in found)]));
  byId("rows").replaceChildren(...rows);
  byId("rows").hidden = !rows.length;

  const wasHeard = Object.keys(found).length > 0 || search;
  const missing = Object.keys(MISSING).filter((name) => name in found && !setups.some((setup) => setup.for?.includes(name)));
  const notes = Object.keys(TIPS).filter((name) => name in found).map((name) => TIPS[name]);
  let title = "Here’s your Sanderling";
  if (!rows.length) title = "fast" in found || notes.length || (wasHeard && !missing.length) ? "You’re all set" : "Let’s keep it simple";
  byId("result").textContent = title;
  byId("said").firstElementChild.textContent = text;
  if (missing.length) notes.push(`There's nothing for ${list(missing.map((name) => MISSING[name]))} yet.`);
  if (!wasHeard) notes.push("I found no setting for that, so everything stays as it comes.");
  byId("missing").textContent = notes.join(" ");
  byId("missing").hidden = !notes.length;

  const already = [];
  if (before.ad_blocking) already.push("ads and trackers are blocked");
  if (before.pop_up_blocking) already.push("so are pop-ups");
  byId("already").textContent = already.length ? `Already on: ${already.join(", and ")}.` : "";

  scenery.go(PLACES.find(([name]) => name in found)?.[1] ?? usual());
  byId("ask").hidden = true;
  byId("answer").hidden = false;
  document.documentElement.classList.add("answered");
  byId("result").focus({ preventScroll: true });
}

/** Back to the question, with everything as it was. */
function again() {
  enqueue(async () => {
    for (const setup of SETUPS) {
      for (const name of Object.keys(setup.set)) if (name in before) await change(name, before[name]);
    }
    await change("search", before.search);
  });
  byId("answer").hidden = true;
  byId("ask").hidden = false;
  document.documentElement.classList.remove("answered");
  byId("words").focus();
  scenery.go(usual());
}

function offers() {
  const all = [];
  if (now.can_import) {
    all.push(make("button", { type: "button", onclick: () => enqueue(() => ask("import")) }, "Import from my old browser"));
  }
  if (now.default_browser === false) {
    const button = make("button", { type: "button" }, "Make it my default");
    button.addEventListener("click", () => enqueue(() => ask("become_default_browser")));
    all.push(button);
  }
  byId("offers").replaceChildren(...all);
  byId("offers").hidden = !all.length;
}

/** The browser calls it when something has changed outside of the page, such as in the system. */
window.refresh = () => enqueue(async () => {
  now = await ask("get");
  offers();
});

// What it takes

const METER_SECONDS = 2;

/** Shows what the whole browser takes, as the system counts it, and how little draws the scene. */
function meter() {
  const pause = byId("pause");
  const label = () => (pause.textContent = scenery.moves ? "Pause scene" : "Play scene");
  pause.addEventListener("click", () => {
    scenery.pause(scenery.moves);
    label();
  });
  scenery.stopped = label;
  label();
  let last;
  const measure = async () => {
    const all = { ...(await ask("resources")), at: performance.now() };
    const parts = [`Scene: ${Math.round(all.scene_bytes / 1000)} KB of code, no video`];
    if (all.memory_bytes) parts.push(`Sanderling: ${Math.round(all.memory_bytes / 1e6)} MB`);
    if (last && all.processor_seconds >= last.processor_seconds) {
      const share = (all.processor_seconds - last.processor_seconds) / ((all.at - last.at) / 1000) / all.processors;
      parts.push(`${(share * 100).toFixed(share < .1 ? 1 : 0)}% CPU`);
    }
    last = all;
    byId("takes").textContent = parts.join(" · ");
    byId("takes").title = `All ${all.processes} processes together, without the graphics card. CPU is the share of the whole processor.`;
    byId("meter").hidden = false;
  };
  const again = async () => {
    // Measuring should cost nothing that nobody sees.
    if (!document.hidden && !scenery.rests) await measure().catch(() => {});
    setTimeout(again, METER_SECONDS * 1000);
  };
  again();
}

function usual() {
  const hour = new Date().getHours();
  return hour >= 7 && hour < 19 ? "morning" : "night";
}

async function show() {
  const dark = matchMedia("(prefers-color-scheme: dark)");
  const follow = () => document.documentElement.classList.toggle("dark", dark.matches);
  dark.addEventListener("change", follow);
  follow();
  scenery.go(usual());

  const words = byId("words");
  const submit = () => {
    const text = words.value.trim().replace(/\s+/g, " ");
    if (!text) return words.focus();
    enqueue(() => answer(text));
  };
  byId("ask").addEventListener("submit", (event) => {
    event.preventDefault();
    submit();
  });
  words.addEventListener("keydown", (event) => {
    if (event.key !== "Enter" || event.shiftKey || event.isComposing) return;
    event.preventDefault();
    submit();
  });
  byId("examples").append(...EXAMPLES.map((text) => {
    const button = make("button", { type: "button" }, text);
    button.addEventListener("click", () => {
      words.value = text;
      submit();
    });
    return button;
  }));
  byId("again").addEventListener("click", again);
  for (const id of ["skip", "done"]) byId(id).addEventListener("click", () => enqueue(() => ask("done")));

  before = now = await ask("get");
  offers();
  document.body.dataset.ready = "";
  // After the first picture, which should not wait for it.
  requestAnimationFrame(() => setTimeout(async () => {
    await scenery.start().catch(() => {});
    if (scenery.isReady) meter();
  }, 60));
}

enqueue(show);
