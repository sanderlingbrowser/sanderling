// The extension's service worker. The tests' other scripts ask it things.
importScripts("helper.js", "/shared.js");

let installEvents = 0;
self.addEventListener("install", (event) => { installEvents += 1; event.waitUntil(skipWaiting()); });

const noted = (async () => {
  const { starts = 0 } = await chrome.storage.session.get("starts");
  await chrome.storage.session.set({ starts: starts + 1 });
})();
chrome.runtime.onInstalled.addListener(({ reason }) => chrome.storage.session.set({ installed: reason }));
chrome.alarms.onAlarm.addListener(({ name }) => chrome.storage.session.set({ alarm: name }));
chrome.storage.onChanged.addListener((changes, area) => {
  if (area === "sync" && changes.color) chrome.storage.session.set({ color: changes.color.newValue });
});
chrome.commands.onCommand.addListener((command, tab) => chrome.storage.session.set({ command: [command, tab.id] }));

chrome.runtime.onMessage.addListener((message, sender, reply) => {
  switch (message.type ?? "ping") {
    // For the page that nobody sees.
    case "offscreen": return;
    case "ping": reply({ pong: message.ping + 1 }); return;
    case "sender": reply(sender); return;
    case "slowly": setTimeout(() => reply("slow"), 20); return true;
    case "promise": return Promise.resolve("promised");
    case "failure": return Promise.reject(new Error("on purpose"));
    case "worker":
      noted.then(() => reply({ helper: helperRan + sharedRan, installEvents, isWorker: self === globalThis && typeof clients.claim === "function", window: typeof __sanderlingHost }));
      return true;
    case "ask tab":
      chrome.tabs.sendMessage(sender.tab.id, { ask: 3 }, { documentId: sender.documentId }).then(reply);
      return true;
  }
});

chrome.runtime.onConnect.addListener((port) => {
  port.onMessage.addListener((message) => {
    if (message === "end") port.disconnect();
    else port.postMessage([port.name, port.sender.id === chrome.runtime.id, message * 2]);
  });
});
