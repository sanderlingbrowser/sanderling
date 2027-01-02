// Runs in the extension's own page. The page's address has the test site's address in it.
const early = typeof chrome.runtime?.sendMessage;
addEventListener("load", async () => {
  const results = {};
  const check = async (name, test) => {
    try {
      const value = await Promise.race([
        test(),
        new Promise((resolve) => setTimeout(() => resolve("timed out"), 10000)),
      ]);
      results[name] = value === undefined ? "undefined" : value;
    } catch (error) {
      results[name] = `threw ${error}`;
    }
    document.documentElement.dataset.last = name;
  };
  const fails = async (test, message = "") => {
    try { return `did not fail: ${JSON.stringify(await test())}`; } catch (error) { return String(error).includes(message) || String(error); }
  };
  const until = async (test) => {
    for (;;) {
      const value = await test();
      if (value) return value;
      await new Promise((resolve) => setTimeout(resolve, 10));
    }
  };
  const site = new URLSearchParams(location.search).get("site");
  const { runtime, tabs, storage } = chrome;

  await check("API is there before the page's scripts", () => early === "function" && typeof __sanderlingHost === "undefined");
  await check("origin", () => location.origin === `chrome-extension://${runtime.id}` && origin === location.origin);
  await check("kinds of documents", () => {
    const xml = new DOMParser().parseFromString("<a/>", "text/xml");
    const html = new DOMParser().parseFromString("a", "text/html");
    return document instanceof HTMLDocument && document.constructor.name === "HTMLDocument" && html instanceof HTMLDocument
      && !(xml instanceof HTMLDocument) && document.title === "Extension page" && Object.hasOwn(document, "location");
  });
  await check("modules that wait", async () => {
    const errors = [];
    const note = (event) => { errors.push(event.message); event.preventDefault(); };
    addEventListener("error", note);
    for (const src of ["waits.js", "waits.js?fail"]) {
      const script = document.createElement("script");
      Object.assign(script, { type: "module", src });
      const done = new Promise((resolve) => addEventListener("waited", resolve, { once: true }));
      document.body.append(script);
      await done;
      await new Promise((resolve) => setTimeout(resolve, 20));
    }
    removeEventListener("error", note);
    return errors.length === 1 && errors[0].includes("on purpose");
  });
  await check("secure context", () => isSecureContext);
  await check("policy stops inline scripts", () => window.inlineRan === undefined);
  await check("messages in stylesheets", () => getComputedStyle(document.body, "::before").content === '"Test extension"');
  await check("frames", () => frames[0].document.title === "Inner" && typeof frames[0].chrome.runtime.id === "string");
  await check("localStorage", () => { localStorage.setItem("a", "b"); return localStorage.getItem("a") === "b"; });

  await check("answer", async () => (await runtime.sendMessage({ ping: 1 })).pong === 2);
  await check("slow answer", async () => (await runtime.sendMessage({ type: "slowly" })) === "slow");
  await check("promise as answer", async () => (await runtime.sendMessage({ type: "promise" })) === "promised");
  await check("messages with an empty id", async () => {
    for (const id of [null, undefined, "", runtime.id]) {
      if ((await runtime.sendMessage(id, { ping: 1 }))?.pong !== 2) return `answer for ${id}`;
      const said = await new Promise((resolve) => {
        const port = runtime.connect(id, { name: "named" });
        port.onMessage.addListener((message) => { port.disconnect(); resolve(message); });
        port.postMessage(1);
      });
      if (said[0] !== "named") return `port for ${id}`;
    }
    return (await runtime.sendMessage(null)) === undefined;
  });
  await check("port to an extension that is not there", () => new Promise((resolve) => {
    const port = runtime.connect("a".repeat(32), { name: "test" });
    port.onDisconnect.addListener(() => resolve(true));
    port.onMessage.addListener(() => resolve("answered"));
    port.postMessage(1);
  }));
  await check("failure as answer", () => fails(() => runtime.sendMessage({ type: "failure" }), "on purpose"));
  await check("no answer", async () => (await runtime.sendMessage({ type: "nothing" })) === undefined);
  await check("service worker", async () => {
    const worker = await runtime.sendMessage({ type: "worker" });
    return JSON.stringify(worker) === '{"helper":"helper shared","installEvents":1,"isWorker":true,"window":"undefined"}' || worker;
  });
  await check("sender", async () => {
    const sender = await runtime.sendMessage({ type: "sender" });
    return (sender.url === location.href && sender.origin === origin && sender.tab.id === (await tabs.getCurrent()).id) || sender;
  });
  await check("onInstalled", () => until(async () => (await storage.session.get("installed")).installed === "install"));

  await check("port", () => new Promise((resolve) => {
    const port = runtime.connect({ name: "test" });
    const received = [];
    port.onMessage.addListener((message) => {
      received.push(message);
      if (received.length === 2) port.postMessage("end");
    });
    port.onDisconnect.addListener(() => resolve(JSON.stringify(received) === '[["test",true,2],["test",true,4]]' || received));
    port.postMessage(1);
    port.postMessage(2);
  }));

  // Although the policy in the manifest does not name them.
  await check("own files", async () => (await (await fetch("accessible/file.txt")).text()).startsWith("for web pages"));
  await check("no such file", () => fails(() => fetch("missing.txt")));
  await check("nothing outside the folder", () => fails(() => fetch("..%2f..%2fCargo.toml")));
  await check("other sites", async () => {
    const response = await fetch(`${site}data.json`);
    return response.url === `${site}data.json` && response.type !== "opaque" && (await response.json()).list[1] === 2;
  });
  // Unlike 127.0.0.1, this one does not count as secure.
  await check("other sites without https", async () => {
    const response = await fetch(`${site.replace("127.0.0.1", "plain.example")}data.json`);
    return (await response.json()).list[1] === 2;
  });
  await check("other sites without permission", () => fails(() => fetch(`${site.replace("127.0.0.1", "localhost")}data.json`)));

  await check("tabs", async () => {
    const [tab] = await tabs.query({ active: true, currentWindow: true });
    const same = await tabs.get(tab.id);
    return tab.url === location.href && same.id === tab.id && (await tabs.query({ url: "https://*/*" })).length === 0;
  });
  await check("tabs with a page of the extension", async () => {
    const open = await tabs.query({ url: runtime.getURL("page.html*") });
    return open.length === 1 && (await tabs.query({ url: runtime.getURL("other.html") })).length === 0;
  });
  await check("pinned tabs", async () => {
    const news = [];
    const listener = (id, change) => "pinned" in change && news.push(change.pinned);
    tabs.onUpdated.addListener(listener);
    const pinned = await tabs.update({ pinned: true });
    const found = await tabs.query({ pinned: true });
    const ordinary = await tabs.update(pinned.id, { pinned: false });
    await until(() => news.length === 2);
    tabs.onUpdated.removeListener(listener);
    return pinned.pinned && found.length === 1 && !ordinary.pinned && news.join() === "true,false" || news.join();
  });
  await check("changing the address", () => {
    const before = location.href;
    history.replaceState(null, "", `${location.pathname}?changed`);
    const { search } = location;
    history.replaceState(null, "", before);
    return search === "?changed" && location.href === before;
  });
  await check("offscreen page", async () => {
    await chrome.offscreen.createDocument({ url: "offscreen.html", reasons: ["DOM_PARSER"], justification: "test" });
    const answer = await until(() => runtime.sendMessage({ type: "offscreen" }).catch(() => null));
    const had = await chrome.offscreen.hasDocument();
    await chrome.offscreen.closeDocument();
    return JSON.stringify([answer, had, await chrome.offscreen.hasDocument()]) === '[[true,"string"],true,false]' || answer;
  });
  await check("MediaSource", () => !MediaSource.isTypeSupported("video/unknown"));
  // Many extensions take these for granted at their start.
  await check("names of what is missing", async () => {
    const { action, gcm, identity, printerProvider, system, tabCapture, tabGroups, windows } = chrome;
    const events = [tabs.onAttached, tabs.onDetached, action.onUserSettingsChanged, gcm.onMessage, printerProvider.onPrintRequested, system.display.onDisplayChanged, tabCapture.onStatusChanged, windows.onBoundsChanged];
    for (const event of events) event.addListener(() => {});
    const names = [tabs.TabStatus.LOADING, tabGroups.Color.BLUE, windows.CreateType.POPUP, identity.AccountStatus.ANY].join();
    const [{ bounds, isPrimary }] = await system.display.getInfo();
    return names === "loading,blue,popup,ANY" && isPrimary && bounds.width === screen.width
      && identity.getRedirectURL("/a") === `https://${runtime.id}.chromiumapp.org/a` && (await fails(() => gcm.register(["1"]), "does not support"));
  });
  await check("Chrome's name", () => / Chrome\/\d+[\d.]+ Safari\/[\d.]+ Sanderling\//.test(navigator.userAgent) && !/Firefox|rv:/.test(navigator.userAgent) && navigator.vendor === "Google Inc." && navigator.userAgentData.brands[0].brand === "Chromium");
  // Google's scripts refuse to go on without it.
  await check("templates are frozen", () => {
    const parts = (strings) => strings;
    const strings = parts`a${1}b`;
    return Object.isFrozen(strings) && Object.isFrozen(strings.raw) && strings.raw.join() === "a,b" && Object.isFrozen(parts``);
  });
  await check("lastError", () => new Promise((resolve) => tabs.get(999, (tab) => {
    resolve(tab === undefined && /No tab/.test(runtime.lastError.message));
    setTimeout(() => (document.documentElement.dataset.lastError = typeof runtime.lastError));
  })));
  await check("tabs.sendMessage", () => fails(() => tabs.sendMessage(999, 1), "Receiving end"));
  await check("windows", async () => (await chrome.windows.getCurrent({ populate: true })).tabs.length === 1);
  await check("permissions", async () => (await chrome.permissions.contains({ permissions: ["storage"], origins: ["http://127.0.0.1/*"] })) && !(await chrome.permissions.contains({ permissions: ["history"] })));
  await check("action", async () => {
    await chrome.action.setBadgeText({ text: "3" });
    return (await chrome.action.getBadgeText({})) === "3" && (await chrome.action.getPopup({})).endsWith("/page.html");
  });
  await check("alarms", async () => {
    await chrome.alarms.create("later", { delayInMinutes: 5 });
    const { name, scheduledTime } = await chrome.alarms.get("later");
    const wait = scheduledTime - Date.now();
    // The browser's clock can be a little ahead of the one that pages see, which is rounded.
    return name === "later" && wait > 290000 && wait < 300100 && (await chrome.alarms.clear("later")) && (await chrome.alarms.get("later")) === undefined;
  });
  await check("storage.onChanged in the background", async () => {
    await storage.sync.set({ color: "red" });
    return until(async () => (await storage.session.get("color")).color === "red");
  });

  document.documentElement.dataset.results = JSON.stringify(results);
  document.documentElement.setAttribute("data-done", "");
});
