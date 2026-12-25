let log = [];
const { webRequest, runtime } = chrome;
const filter = { urls: ["*://127.0.0.1/watched/*"] };
const note = (event, details) => {
  const { url, requestId, type, method, frameId, tabId, statusCode, redirectUrl, error, initiator } = details;
  log.push({ event, path: new URL(url).pathname, requestId, type, method, frameId, tabId, statusCode, redirectUrl, error, initiator });
};
const path = (details) => new URL(details.url).pathname.split("/").pop();

webRequest.onBeforeRequest.addListener((details) => {
  note("onBeforeRequest", details);
  const at = (name) => new URL(name, details.url).href;
  switch (path(details)) {
    case "cancel": return { cancel: true };
    case "slow-cancel": return new Promise((resolve) => setTimeout(resolve, 20, { cancel: true }));
    case "moved": return { redirectUrl: at("new") };
    case "own.js": return { redirectUrl: runtime.getURL("own.js") };
    case "wrong": throw new Error("on purpose");
  }
}, filter, ["blocking"]);
webRequest.onBeforeSendHeaders.addListener(({ requestHeaders }) => {
  const kept = requestHeaders.filter(({ name }) => name !== "Accept-Language");
  return { requestHeaders: [...kept, { name: "X-Added", value: "by the watcher" }] };
}, filter, ["blocking", "requestHeaders"]);
webRequest.onSendHeaders.addListener((details) => {
  log.push({ event: "onSendHeaders", added: details.requestHeaders.some(({ name }) => name === "X-Added") });
}, filter, ["requestHeaders"]);
webRequest.onHeadersReceived.addListener((details) => {
  if (path(details) === "late") return { redirectUrl: new URL("new", details.url).href };
  const others = details.responseHeaders.filter(({ name }) => name !== "x-test");
  return { responseHeaders: [...others, { name: "X-Test", value: "seen" }] };
}, filter, ["responseHeaders", "blocking"]);
for (const event of ["onBeforeRedirect", "onResponseStarted", "onCompleted", "onErrorOccurred"]) {
  webRequest[event].addListener((details) => note(event, details), filter);
}
// These must not hear of anything.
const never = () => log.push({ event: "never" });
webRequest.onBeforeRequest.addListener(never, { ...filter, types: ["font"] });
webRequest.onBeforeRequest.addListener(never, { ...filter, tabId: 12345 }, ["blocking"]);
webRequest.onBeforeRequest.addListener(never, { urls: ["http://localhost/*"] });
webRequest.onCompleted.addListener(never, filter);
webRequest.onCompleted.removeListener(never);

runtime.onMessage.addListener((message, sender, answer) => {
  if (message === "inject") {
    inject(sender).then(answer, (error) => answer(String(error)));
    return true;
  }
  answer(log);
  log = [];
});

// The older functions for scripts and styles.
const inject = async ({ tab, frameId }) => {
  const { tabs, privacy } = chrome;
  const css = { code: "body { letter-spacing: 3px }", frameId };
  await tabs.insertCSS(tab.id, css);
  const spacing = { code: "getComputedStyle(document.body).letterSpacing", frameId };
  const [before] = await tabs.executeScript(tab.id, spacing);
  await tabs.removeCSS(tab.id, css);
  const [after] = await new Promise((resolve) => tabs.executeScript(tab.id, spacing, resolve));
  const [file] = await tabs.executeScript(tab.id, { file: "/own.js", allFrames: true });
  // Reaches into shadow trees, wins over the page, and does not show.
  await tabs.executeScript(tab.id, { code: `{
    const host = document.body.appendChild(document.createElement("div"));
    host.attachShadow({ mode: "open" }).innerHTML = '<p style="letter-spacing: 1px !important">a</p>';
    globalThis.inside = host.shadowRoot.firstChild;
    globalThis.count = document.querySelectorAll("style").length;
  }` });
  const strong = { code: "p { letter-spacing: 7px !important }" };
  const look = { code: "getComputedStyle(inside).letterSpacing + (document.querySelectorAll('style').length - count)" };
  await tabs.insertCSS(tab.id, strong);
  const [with_] = await tabs.executeScript(tab.id, look);
  await tabs.removeCSS(tab.id, strong);
  const [without] = await tabs.executeScript(tab.id, look);
  const { value } = await privacy.websites.hyperlinkAuditingEnabled.get({});
  const idle = await new Promise((resolve) => requestIdleCallback(resolve));
  return [before, after, file, with_, without, value, idle.timeRemaining() > 0].join();
};
