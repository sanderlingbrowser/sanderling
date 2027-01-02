"use strict";

const byId = (id) => document.getElementById(id);
/** What the browser said last. */
let known = null;
/** Whether the user wants to say something else. */
let isChanging = false;
/** Whether the microphone, or what it needs, is at work. */
let showsEar = false;

async function ask(wish) {
  const answer = await fetch("/_ask?" + encodeURIComponent(JSON.stringify(wish)));
  show(await answer.json());
}

const plural = (count, one, more) => `${count} ${count === 1 ? one : more}`;

function time(seconds) {
  const minutes = Math.floor(seconds / 60);
  const hours = Math.floor(minutes / 60);
  if (minutes === 0) return "less than a minute";
  return hours > 0
    ? `${plural(hours, "hour", "hours")} ${plural(minutes % 60, "minute", "minutes")}`
    : plural(minutes, "minute", "minutes");
}

/** How it has gone so far. */
function sum(work) {
  const parts = [time(work.seconds)];
  if (work.asked > 0) parts.push(work.went_back === 1 ? "back on track once" : `back on track ${work.went_back} times`);
  return parts.join(" · ");
}

function show(state) {
  known = state;
  const work = state.work;
  const isAsking = !work || isChanging;
  byId("ask").hidden = !isAsking;
  byId("on").hidden = isAsking;
  byId("start").textContent = work ? "Change it" : "Start focusing";
  byId("hint").textContent = state.model === "missing" && !work
    ? "The first time, this downloads a small model (34 MB) that judges pages right here." : "";
  const last = work ? null : state.last;
  byId("result").hidden = !last;
  if (last) byId("result").textContent = `Nice work on “${last.task}”: ${sum(last)}.`;
  if (work) {
    byId("now").textContent = work.task;
    byId("state").textContent = work.break_left ? `On a break for ${time(work.break_left + 59)}, then back to` : "You’re focusing on";
    byId("numbers").textContent = sum(work);
    byId("pause").textContent = work.break_left ? "End the break" : "Take 5 minutes";
  }
  const percent = state.model.coming;
  const hasFailed = state.model === "failed";
  byId("model").hidden = !work || (percent === undefined && !hasFailed);
  byId("model-bar").hidden = hasFailed;
  byId("model-bar").value = percent ?? 0;
  byId("again").hidden = !hasFailed;
  byId("model-text").textContent = hasFailed
    ? "The small model didn’t arrive. Until it’s here, only well-known game and video sites get a question."
    : `Getting the small model that judges pages, just this once: ${percent ?? 0} %`;
  showsEar = showEar(state.ear);
  document.body.hidden = false;
}

function focusTask() {
  byId("task").focus();
  byId("task").select();
}

byId("form").addEventListener("submit", (event) => {
  event.preventDefault();
  const task = byId("task").value.trim();
  if (!task) return focusTask();
  isChanging = false;
  earNote = "";
  ask({ begin: task });
});
byId("task").addEventListener("keydown", (event) => {
  if (event.key === "Enter" && !event.shiftKey && !event.isComposing) {
    event.preventDefault();
    byId("form").requestSubmit();
  }
});
byId("done").addEventListener("click", async () => {
  byId("task").value = "";
  await ask("end");
  focusTask();
});
byId("pause").addEventListener("click", () => ask(known.work.break_left ? "end_break" : "break"));
byId("change").addEventListener("click", () => {
  isChanging = true;
  byId("task").value = known.work.task;
  show(known);
  focusTask();
});
byId("again").addEventListener("click", () => ask("fetch"));

const EAR_FAILED = {
  download: "The speech model didn’t arrive. You can try again, or type.",
  no_microphone: "There’s no microphone on this computer that Sanderling can find. You can type instead.",
  denied: "Your system doesn’t let Sanderling use the microphone. You can change that in its privacy settings, or type.",
  microphone: "The microphone didn’t start. Another program may be using it.",
  nothing: "I didn’t catch that. Press the microphone and try again, or type.",
};
/** What the user has to read about the microphone, until something else happens. */
let earNote = "";
/** Whether the page asks how the listening goes. */
let isHearing = false;
/** Whether the user speaks to this page, and not to another one like it. */
let isSpokenTo = false;

/** What the microphone is doing now. */
function showEar(ear) {
  const level = ear.listening;
  const isThinking = ear === "thinking";
  const isOn = level !== undefined || ear === "starting";
  if (isOn || isThinking) earNote = "";
  if (ear === "ready" && earNote === WANTS_EAR) earNote = "All set. Press the microphone and say it.";
  if (ear.failed) earNote = EAR_FAILED[ear.failed];
  if (ear.heard !== undefined) {
    const task = byId("task");
    task.value = [task.value.trim(), ear.heard].filter(Boolean).join(" ").slice(0, task.maxLength);
    earNote = "Is that right? Change what you like, then start.";
    task.focus();
  }
  const button = byId("speak");
  button.classList.toggle("hears", isOn);
  button.classList.toggle("thinks", isThinking);
  button.style.setProperty("--level", level ?? 0);
  button.disabled = isThinking || ear.coming !== undefined;
  button.ariaLabel = button.title = isOn ? "I’m done speaking" : "Say it";
  const text = ear.coming !== undefined ? `Getting the speech model, just this once: ${ear.coming} %`
    : ear === "starting" ? "Opening the microphone…"
    : level !== undefined ? "I’m listening. What are you working on?"
    : isThinking ? "Writing it down…" : earNote;
  byId("ear").hidden = !text;
  // Screen readers say it again each time it is set.
  if (byId("ear-text").textContent !== text) byId("ear-text").textContent = text;
  byId("ear-bar").hidden = ear.coming === undefined;
  byId("ear-bar").value = ear.coming ?? 0;
  byId("ear-yes").parentElement.hidden = !(ear === "missing" && earNote === WANTS_EAR);
  const goesOn = isOn || isThinking || ear.coming !== undefined;
  if (goesOn && !isHearing) hear();
  return goesOn;
}

const WANTS_EAR = "To understand you, Sanderling needs a speech model (63 MB, just once). It works right here, so your voice never leaves this computer.";

/** Asks again and again. When nobody asks any more, the browser closes the microphone. */
async function hear() {
  isHearing = true;
  do {
    await new Promise((done) => setTimeout(done, 100));
    const isAway = document.hidden && known.ear.coming === undefined;
    if (isAway && !isSpokenTo) break;
    await ask(isAway ? "stop_listening" : "get");
  } while (showsEar);
  isHearing = false;
  isSpokenTo = false;
}

byId("speak").addEventListener("click", () => {
  if (byId("speak").classList.contains("hears")) return ask("finish");
  if (known.ear === "missing") {
    earNote = WANTS_EAR;
    show(known);
    return byId("ear").scrollIntoView({ block: "nearest" });
  }
  isSpokenTo = true;
  ask("listen");
});
byId("ear-yes").addEventListener("click", () => ask("fetch_ear"));
byId("ear-no").addEventListener("click", () => {
  earNote = "";
  show(known);
  byId("task").focus();
});

/** The browser calls it when something has changed. */
window.refresh = () => ask("get");
setInterval(() => { if (!document.hidden && known?.work) ask("get"); }, 15000);
ask("get").then(() => { if (!known.work) focusTask(); });
