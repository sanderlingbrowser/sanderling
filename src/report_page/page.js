"use strict";

// What the browser takes, in letters. The tests compare these with `mod.rs`.
const LONGEST_TEXT = 4000;
const LONGEST_ADDRESS = 1000;
const LONGEST_IN_MAIL = 1200;

const SUBJECTS = { site: "A site does not work", crash: "A crash", other: "Something else" };

const byId = (id) => document.getElementById(id);
/** Counts letters like the browser, and not halves of them. */
const lengthOf = (text) => [...text].length;

/** What the browser knows. */
let known = null;
/** The parts that the user can leave out: their name, whether they stay in, and what they say. */
let parts = [];
let isBusy = false;

async function ask(wish) {
  const answer = await fetch("/_ask?" + encodeURIComponent(JSON.stringify(wish)));
  const content = await answer.json();
  if (content.error) throw new Error(content.error);
  return content;
}

const kind = () => document.querySelector("[name=kind]:checked").value;

/** What goes out. The page shows this, and no other report is ever made. */
function report() {
  const report = { kind: kind(), text: byId("text").value.trim(), version: known.version };
  for (const part of parts) {
    const value = part.value();
    if (part.box.checked && value !== "") report[part.name] = value;
  }
  return report;
}

function asText(report) {
  const lines = [`About: ${SUBJECTS[report.kind]}`, `What happened: ${report.text || "(nothing written yet)"}`];
  if (report.page) lines.push(`Page: ${report.page}`);
  if (report.ad_blocking !== undefined) lines.push(`Ad blocking: ${report.ad_blocking ? "on" : "off"}`);
  lines.push(`Version: Sanderling ${report.version}`);
  if (report.system) lines.push(`System: ${report.system}`);
  for (const error of report.errors ?? []) lines.push(`Error: ${error}`);
  return lines.join("\n");
}

function show() {
  const now = report();
  byId("all").textContent = asText(now);
  const length = lengthOf(now.text);
  const isLong = length > LONGEST_TEXT;
  const isLongForMail = length > LONGEST_IN_MAIL;
  byId("count").textContent = isLong
    ? `${length - LONGEST_TEXT} letters too many.`
    : isLongForMail ? "Too long for an email program. You can copy it into one." : "";
  const isPageLong = lengthOf(now.page ?? "") > LONGEST_ADDRESS;
  // A site without its name, or nothing but a version, helps nobody.
  const saysSomething = now.text !== "" || now.kind === "crash" && now.errors || now.kind === "site" && now.page;
  byId("send").disabled = isBusy || isLong || isPageLong || !saysSomething;
  byId("mail").disabled = isBusy || isLongForMail || isPageLong;
}

function say(text, isProblem = false) {
  byId("said").textContent = text;
  byId("said").classList.toggle("problem", isProblem);
}

/** Adds a line with a box to tick. `content` is an element or a text. */
function addPart(name, title, isIn, content, value) {
  const box = Object.assign(document.createElement("input"), { type: "checkbox", checked: isIn, id: `has-${name}` });
  const words = document.createElement("div");
  words.className = "words";
  const label = Object.assign(document.createElement("label"), { htmlFor: box.id, textContent: title });
  const note = document.createElement("div");
  note.className = "note";
  note.append(content);
  words.append(label, note);
  const row = document.createElement("div");
  row.className = "row";
  row.append(box, words);
  byId("parts").append(row);
  box.addEventListener("change", show);
  parts.push({ name, box, value });
}

function build() {
  const { problem, system, errors } = known;
  document.querySelector(`[name=kind][value=${problem.kind}]`).checked = true;
  const page = Object.assign(document.createElement("input"), {
    type: "text", value: problem.page ?? "", spellcheck: false, placeholder: "https://",
  });
  page.setAttribute("aria-label", "Address of the page");
  const address = document.createElement("div");
  address.append(page, "An address can say something private. Change it, or untick it to leave it out.");
  // After a crash the address helps, but the report is not about the site, so the user adds it.
  addPart("page", "The address of the page", problem.kind === "site", address, () => page.value.trim());
  page.addEventListener("input", () => {
    parts[0].box.checked = true;
    show();
  });
  if (problem.ad_blocking !== null) {
    const state = problem.ad_blocking ? "On for this site" : "Off for this site";
    addPart("ad_blocking", "Ad blocking", problem.kind === "site", state, () => problem.ad_blocking);
  }
  addPart("system", "Your system", true, system, () => system);
  if (errors.length) {
    const title = "The latest errors inside Sanderling";
    addPart("errors", title, true, "Places in our code, without addresses or contents of pages.", () => errors);
  }
  byId("send").hidden = !known.can_send;
  byId("mail").classList.toggle("main", !known.can_send);
  byId("where").textContent = known.can_send
    ? `Send gives the report to us without your name or email address. An email to ${known.mail} shows us your address, and we can answer it.`
    : `The email goes to ${known.mail} when you send it in your email program. It shows us your address, so we can answer.`;
}

async function hand(wish, isGone) {
  isBusy = true;
  show();
  say(wish === "send" ? "Sending…" : "");
  try {
    await ask({ [wish]: report() });
    isGone();
  } catch (error) {
    say(error.message, true);
  }
  isBusy = false;
  show();
}

byId("send").addEventListener("click", () => hand("send", () => {
  document.querySelector("main").hidden = true;
  byId("thanks").hidden = false;
  document.querySelector("#thanks h1").focus();
}));
byId("mail").addEventListener("click", () => hand("mail", () => {
  say("Your email program has the report now. It goes out when you send it there.");
}));
byId("copy").addEventListener("click", async () => {
  try {
    await navigator.clipboard.writeText(asText(report()));
    say("Copied.");
  } catch {
    getSelection().selectAllChildren(byId("all"));
    say("Press Ctrl+C to copy it.");
  }
});
byId("text").addEventListener("input", show);
byId("kinds").addEventListener("change", show);

(async () => {
  const number = Number(new URLSearchParams(location.search).get("problem"));
  known = await ask({ get: Number.isSafeInteger(number) && number >= 0 ? number : null });
  build();
  show();
  document.body.hidden = false;
  byId("text").focus();
  document.title = "Report a problem to Sanderling";
})();
