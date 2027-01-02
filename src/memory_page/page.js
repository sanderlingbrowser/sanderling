"use strict";

/** How long to wait between two looks, in milliseconds. */
const PAUSE = 2000;

const byId = (id) => document.getElementById(id);

/** Leaves alone what is the same, so that a screen reader or a selection keeps its place. */
function write(element, text) {
  if (element.textContent !== text) element.textContent = text;
}

function size(bytes) {
  if (bytes === null) return "–";
  const megabytes = bytes / 1024 / 1024;
  return megabytes < 1 ? "under 1 MB" : `${Math.round(megabytes).toLocaleString("en")} MB`;
}

function count(tabs) {
  const asleep = tabs.filter((tab) => tab.is_asleep).length;
  if (!asleep) return tabs.length ? String(tabs.length) : "–";
  return tabs.length > asleep ? `${tabs.length} (${asleep} asleep)` : `${asleep} (asleep)`;
}

/** Why a site without a tab is here. */
function reason({ tabs, inside, left }) {
  if (tabs.length) return "";
  if (inside.length) return `In a tab of ${inside.join(", ")}`;
  return left ? "Kept for going back to it" : "";
}

async function ask(question) {
  const answer = await fetch("/_ask?" + encodeURIComponent(JSON.stringify(question)));
  const content = await answer.json();
  if (content.error) throw new Error(content.error);
  return content;
}

function newSite() {
  const row = document.createElement("tr");
  const site = document.createElement("th");
  site.scope = "row";
  const note = document.createElement("div");
  note.className = "note";
  site.append(document.createElement("span"), note);
  row.append(site, document.createElement("td"), document.createElement("td"));
  return row;
}

function fillSite(row, site) {
  const [name, tabCount, memory] = row.cells;
  write(name.firstElementChild, site.name);
  write(name.lastElementChild, reason(site));
  write(tabCount, count(site.tabs));
  write(memory, size(site.bytes));
}

/** What the buttons of a tab do, what they say, and what is said once it is done. */
const ACTIONS = [
  ["show", "Go to", ""],
  ["sleep", "Sleep", "sleeps now."],
  ["close", "Close", ""],
];

function newTab() {
  const row = document.createElement("tr");
  row.className = "tab";
  const cell = document.createElement("td");
  cell.colSpan = 3;
  const line = document.createElement("div");
  line.append(document.createElement("span"));
  for (const [action, label, done] of ACTIONS) {
    const button = document.createElement("button");
    button.name = action;
    button.textContent = label;
    button.onclick = () => act(action, JSON.parse(row.dataset.key), row.dataset.name, done, button);
    line.append(button);
  }
  cell.append(line);
  row.append(cell);
  return row;
}

function fillTab(row, { name, is_asleep }) {
  write(row.querySelector("span"), is_asleep ? `${name} (asleep)` : name);
  if (row.dataset.name !== name) {
    row.dataset.name = name;
    for (const button of row.querySelectorAll("button")) {
      button.setAttribute("aria-label", `${button.textContent}: ${name}`);
    }
  }
  // One that is really disabled would lose the focus.
  row.querySelector("[name=sleep]").setAttribute("aria-disabled", is_asleep);
}

async function act(action, place, name, done, button) {
  if (button.getAttribute("aria-disabled") === "true") return;
  write(byId("done"), "");
  try {
    await ask({ [action]: place });
    write(byId("done"), done && `“\u2068${name}\u2069” ${done}`);
  } catch (error) {
    write(byId("done"), `“\u2068${name}\u2069”: ${error.message}`);
  }
  await look().catch(() => {});
  if (action !== "close" || byId("done").textContent) return;
  const isThere = () => [...byId("sites").rows].some((row) => row.dataset.key === JSON.stringify(place));
  // The browser asks the page first, for a second at most.
  for (let time = 0; time < 5 && isThere(); time++) {
    await new Promise((resolve) => setTimeout(resolve, 300));
    await look().catch(() => {});
  }
  if (byId("done").textContent) return;
  write(byId("done"), isThere() ? `“\u2068${name}\u2069” may have something that is not saved. Its window asks.` : `“\u2068${name}\u2069” is closed.`);
}

/** The names of the sites, as they are on the page. */
let order = [];

/** While somebody points at the list or goes through it with the keyboard, no button may move. */
function sort(sites) {
  const list = byId("sites");
  if (list.matches(":hover") || list.querySelector(":focus-visible")) {
    const place = ({ name }) => (order.includes(name) ? order.indexOf(name) : order.length);
    sites.sort((one, other) => place(one) - place(other));
  }
  order = sites.map((site) => site.name);
}

function show({ sites, browser }) {
  sort(sites);
  const list = byId("sites");
  const before = new Map([...list.rows].map((row) => [row.dataset.key, row]));
  const focused = list.querySelector(":focus");
  const alike = () => [...list.querySelectorAll(`[name=${focused.name}]`)];
  const index = focused && alike().indexOf(focused);

  const rows = [];
  const add = (key, make, fill, content) => {
    const row = before.get(key) ?? make();
    row.dataset.key = key;
    fill(row, content);
    rows.push(row);
  };
  for (const site of sites) {
    // No place of a tab looks like that.
    add(`site ${site.name}`, newSite, fillSite, site);
    for (const tab of site.tabs) add(JSON.stringify(tab.place), newTab, fillTab, tab);
  }
  for (const row of before.values()) if (!rows.includes(row)) row.remove();
  rows.forEach((row, at) => {
    if (list.rows[at] !== row) list.insertBefore(row, list.rows[at] ?? null);
  });
  if (focused && document.activeElement !== focused) {
    // Its row has moved or gone. Then the next one takes its place.
    const next = focused.isConnected ? focused : alike()[index] ?? alike().at(-1) ?? byId("title");
    next.focus();
  }
  write(byId("browser"), size(browser));
}

let looks = 0;

async function look() {
  const number = ++looks;
  const content = await ask("list");
  // Otherwise a newer look is on its way, which knows what a button has done.
  if (number === looks) show(content);
}

/** One look after the other, and none while nobody can see it. */
(async () => {
  for (;;) {
    if (document.visibilityState === "visible") {
      try {
        await look();
        write(byId("said"), "");
      } catch (error) {
        write(byId("said"), `The numbers are not up to date: ${error.message}`);
      }
      document.body.hidden = false;
      document.title = "Memory used by sites";
    }
    await new Promise((done) => setTimeout(done, PAUSE));
  }
})();
