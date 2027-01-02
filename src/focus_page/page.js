"use strict";

const byId = (id) => document.getElementById(id);
/** What the browser said last. */
let known = null;
/** Whether the user wants to say something else. */
let isChanging = false;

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

/** The browser calls it when something has changed. */
window.refresh = () => ask("get");
setInterval(() => { if (!document.hidden && known?.work) ask("get"); }, 15000);
ask("get").then(() => { if (!known.work) focusTask(); });
