// Once, although this page closes when it has nothing to do.
chrome.runtime.onInstalled.addListener(() => {
  chrome.contextMenus.create({ id: "any", title: "Anything", contexts: ["all"] });
  chrome.contextMenus.create({ id: "find", title: "Find “%s”", contexts: ["selection"] });
  const parentId = chrome.contextMenus.create({ title: "Links", contexts: ["link"] });
  chrome.contextMenus.create({ id: "check", title: "Check", type: "checkbox", parentId, contexts: ["link"] });
});
let clicked;
const heard = [];
for (const name of ["onClicked", "onButtonClicked", "onClosed"]) {
  chrome.notifications[name].addListener((...args) => heard.push([name, ...args]));
}
for (const name of ["onCreated", "onRemoved", "onChanged", "onMoved"]) {
  chrome.bookmarks[name].addListener((id) => heard.push([name, id]));
}
chrome.cookies.onChanged.addListener(({ removed, cause, cookie }) => heard.push([removed, cause, cookie.value]));
chrome.downloads.onCreated.addListener(({ url, state }) => heard.push(["onCreated", url, state]));
chrome.downloads.onChanged.addListener(({ id, state, error, exists }) => heard.push(["onChanged", id, state?.current, error?.current, exists?.current]));
chrome.downloads.onErased.addListener((id) => heard.push(["onErased", id]));
chrome.idle.onStateChanged.addListener((state) => heard.push([state]));
chrome.runtime.onUserScriptMessage.addListener((message, sender, reply) => {
  reply(`${message}, ${new URL(sender.url).search}`);
});
chrome.contextMenus.onClicked.addListener((info, tab) => {
  clicked = { ...info, tab: tab.url };
});
chrome.runtime.onMessage.addListener(({ api, argument }, sender) => {
  if (api === "clicked") return Promise.resolve(clicked);
  if (api === "heard") return Promise.resolve(heard.splice(0));
  if (api === "downloadBlob") {
    const url = URL.createObjectURL(new Blob([argument]));
    const download = chrome.downloads.download({ url, filename: "blob.txt" });
    return download.finally(() => URL.revokeObjectURL(url));
  }
  if (api === "locks") return tryLocks();
  const [namespace, name] = api.split(".");
  if (argument?.target) argument.target.tabId = sender.tab.id;
  return chrome[namespace][name](...(argument === undefined ? [] : [argument]));
});

// The other page is a frame, which has the same locks and loses them when it is removed.
async function tryLocks() {
  const steps = [];
  const frame = document.createElement("iframe");
  frame.src = chrome.runtime.getURL("locks.html");
  const isHeld = new Promise((resolve) => addEventListener("message", resolve, { once: true }));
  document.documentElement.append(frame);
  await isHeld;
  await navigator.locks.request("a", { ifAvailable: true }, (lock) => steps.push(lock));
  const { held } = await navigator.locks.query();
  steps.push(held.map(({ name, mode }) => `${mode} ${name}`));
  const signal = AbortSignal.abort("no");
  await navigator.locks.request("a", { signal }, () => {}).catch((reason) => steps.push(reason));
  const stop = new AbortController();
  const given = navigator.locks.request("a", { signal: stop.signal }, () => {});
  stop.abort("late");
  await given.catch((reason) => steps.push(reason));
  const first = navigator.locks.request("a", async ({ mode }) => {
    steps.push(mode);
    await new Promise((resolve) => setTimeout(resolve, 20));
    steps.push("done");
  });
  const others = ["b", "c"].map((step) => navigator.locks.request("a", { mode: "shared" }, async () => {
    steps.push(step);
    await new Promise((resolve) => setTimeout(resolve, 20));
    steps.push(step);
    return step;
  }));
  frame.remove();
  await first;
  steps.push(...(await Promise.all(others)));
  steps.push((await navigator.locks.query()).held.length);
  return steps;
}
