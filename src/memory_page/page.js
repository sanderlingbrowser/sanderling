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

function tabs({ awake, asleep }) {
  if (!asleep) return awake ? String(awake) : "–";
  return awake ? `${awake + asleep} (${asleep} asleep)` : `${asleep} (asleep)`;
}

/** Why a site without a tab is here. */
function reason({ awake, asleep, inside, left }) {
  if (awake || asleep) return "";
  if (inside.length) return `In a tab of ${inside.join(", ")}`;
  return left ? "Kept for going back to it" : "";
}

function newRow() {
  const row = document.createElement("tr");
  const site = document.createElement("th");
  site.scope = "row";
  const note = document.createElement("div");
  note.className = "note";
  site.append(document.createElement("span"), note);
  row.append(site, document.createElement("td"), document.createElement("td"));
  return row;
}

function show({ sites, browser }) {
  const list = byId("sites");
  while (list.rows.length > sites.length) list.lastElementChild.remove();
  while (list.rows.length < sites.length) list.append(newRow());
  sites.forEach((site, index) => {
    const [name, tabCount, memory] = list.rows[index].cells;
    write(name.firstElementChild, site.name);
    write(name.lastElementChild, reason(site));
    write(tabCount, tabs(site));
    write(memory, size(site.bytes));
  });
  write(byId("browser"), size(browser));
}

async function look() {
  const answer = await fetch("/_ask?" + encodeURIComponent('"list"'));
  const content = await answer.json();
  if (content.error) throw new Error(content.error);
  show(content);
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
