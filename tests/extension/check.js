// Runs in the isolated world on tests/pages/hostile.html and leaves its results in the DOM.
(async () => {
  const results = {};
  const check = async (name, test) => {
    try {
      const value = await Promise.race([
        test(),
        new Promise((resolve) => setTimeout(() => resolve("timed out"), 15000)),
      ]);
      results[name] = value === undefined ? "undefined" : value;
    } catch (error) {
      results[name] = `threw ${error}`;
    }
    document.documentElement.setAttribute("data-last", name);
  };
  const target = document.getElementById("target");
  const soon = (setUp) => new Promise(setUp);

  await check("page variables are hidden", () => typeof pageVariable === "undefined" && window.pageVariable === undefined);
  await check("page functions are hidden", () => typeof pageFunction === "undefined");
  await check("scripts of one extension share a world", () => startState.ready === "loading" && !startState.hasBody);
  await check("prototypes are clean", () => target.getAttribute("title") === "real" && [1, 2].map((x) => x * 2).join() === "2,4");
  await check("instanceof works", () => target instanceof HTMLDivElement && target instanceof Node && document instanceof Document && document instanceof HTMLDocument && !(document instanceof XMLDocument) && window instanceof Window);
  await check("constructor is ours", () => target.constructor === HTMLDivElement && Object.getPrototypeOf(target) === HTMLDivElement.prototype);
  await check("views keep their identity", () => document.getElementById("target") === target && document.body === document.body && target.ownerDocument === document);
  await check("window is ours", () => window === globalThis && self === window && document.defaultView === window && window.window === window && top === window && parent === window && frames === window);
  await check("page expandos are hidden", () => target.pageExpando === undefined && !("pageExpando" in target));
  target.worldExpando = { secret: 1 };
  document.worldExpando = 1;
  await check("our expandos stay", () => document.getElementById("target").worldExpando.secret === 1 && document.worldExpando === 1);
  await check("named elements are not globals over ours", () => typeof window.target === "object" || window.target === undefined);

  await check("collections", () => {
    const spans = document.querySelectorAll("#target span");
    return spans.length === 2 && spans[0].textContent === "a" && [...spans].map((s) => s.textContent).join("") === "ab"
      && spans[1] === target.lastElementChild && target.children.length === 2 && target.children[0] === spans[0]
      && target.getElementsByTagName("span").item(1) === spans[1] && Array.from(target.childNodes).length === 2;
  });
  await check("proxies: dataset", () => {
    target.dataset.fromWorld = "yes";
    return target.getAttribute("data-from-world") === "yes" && Object.keys(target.dataset).includes("fromWorld") && "fromWorld" in target.dataset;
  });
  await check("proxies: localStorage", () => {
    localStorage.setItem("k", "v");
    localStorage.other = "w";
    return localStorage.k === "v" && localStorage.getItem("other") === "w" && Object.keys(localStorage).length === 2;
  });
  await check("class lists and styles", () => {
    target.classList.add("x");
    target.style.color = "red";
    target.style.setProperty("top", "1px");
    return target.className === "x" && getComputedStyle(target).color === "rgb(255, 0, 0)" && target.style.top === "1px";
  });
  await check("messages to the extension's frames, and on to a sandboxed page", async () => {
    const frame = document.createElement("iframe");
    frame.src = chrome.runtime.getURL("accessible/outer.html");
    await soon((resolve) => { frame.onload = resolve; document.body.append(frame); });
    const { port1, port2 } = new MessageChannel();
    const answer = soon((resolve) => (port1.onmessage = ({ data }) => resolve(data)));
    const message = { list: [1, { two: 2 }] };
    message.itself = message;
    frame.contentWindow.postMessage(message, new URL(frame.src).origin, [port2]);
    const { list, api, from } = await answer;
    frame.remove();
    return (list[1].two === 2 && api === "undefined" && from === "null") || JSON.stringify({ list, api, from });
  });
  await check("extension stylesheet", () => getComputedStyle(document.getElementById("styled")).width === "123px");
  await check("creating nodes", () => {
    const made = document.createElement("p");
    made.append("text ", document.createElement("b"));
    made.id = "made-by-world";
    made.mine = 7;
    document.body.appendChild(made);
    return document.getElementById("made-by-world") === made && made.mine === 7 && made instanceof HTMLParagraphElement;
  });
  await check("own objects as arguments", () => {
    const range = document.createRange();
    range.selectNode(document.body);
    getSelection().addRange(range);
    const form = new FormData();
    form.append("a", new Blob(["x"]), "name");
    return getSelection().rangeCount === 1 && form.get("a").name === "name" && URL.createObjectURL(new Blob(["x"])).startsWith("blob:");
  });
  await check("iterators", () => [...new Headers({ a: "b" })].join() === "a,b" && [...new URLSearchParams("c=d").keys()].join() === "c" && [...document.querySelectorAll("html")].length === 1);
  await check("constructors", () => new Event("x") instanceof Event && new URL("/a", location.href).pathname === "/a" && new CustomEvent("x", { detail: 5 }).detail === 5 && new DOMParser().parseFromString("<i>", "text/html").querySelector("i") !== null && new Headers({ a: "b" }).get("a") === "b");
  await check("DOMException", () => {
    try { document.querySelector("]"); } catch (e) { return e instanceof DOMException && e.name === "SyntaxError"; }
  });
  await check("TypeError is ours", () => {
    try { document.appendChild({}); } catch (e) { return e instanceof TypeError; }
  });
  await check("methods called on other objects throw", () => {
    try { Node.prototype.appendChild.call({}, target); } catch (e) { return e instanceof TypeError; }
  });

  await check("events reach us", () => soon((resolve) => {
    target.addEventListener("click", function (event) {
      resolve(event instanceof MouseEvent && event.target === target && this === target && event.currentTarget === target);
    }, { once: true });
    target.click();
  }));
  await check("page events reach us", () => soon((resolve) => {
    document.addEventListener("from-page", (event) => {
      let detail;
      try { detail = event.detail?.a; } catch (e) { detail = "threw"; }
      resolve(event instanceof CustomEvent && detail === 1);
    }, { once: true });
    document.dispatchEvent(new Event("ask-page"));
  }));
  await check("removing listeners", () => {
    let calls = 0;
    const listener = () => calls++;
    target.addEventListener("focusin", listener);
    target.dispatchEvent(new Event("focusin"));
    target.removeEventListener("focusin", listener);
    target.dispatchEvent(new Event("focusin"));
    return calls === 1;
  });
  await check("postMessage", () => soon((resolve) => {
    addEventListener("message", (event) => {
      if (event.data?.reply) resolve(event.data.reply[0] === 42 && event.source === window && event.data.constructor !== undefined);
    });
    postMessage({ question: 41 }, "*");
  }));
  await check("mutation observers", () => soon((resolve) => {
    const observer = new MutationObserver((records, o) => {
      o.disconnect();
      resolve(records.length === 1 && records[0].target === target && records[0].attributeName === "lang" && o === observer);
    });
    observer.observe(target, { attributes: true, attributeFilter: ["lang"] });
    target.lang = "fr";
  }));
  await check("tree walkers with a filter", () => {
    const walker = document.createTreeWalker(target, NodeFilter.SHOW_ELEMENT, { acceptNode: (node) => node.textContent === "b" ? NodeFilter.FILTER_ACCEPT : NodeFilter.FILTER_SKIP });
    return walker.nextNode() === target.lastElementChild && walker.nextNode() === null;
  });
  await check("fetch", async () => {
    const response = await fetch("/data.json");
    const data = await response.json();
    return response instanceof Response && response.ok && data.list[1] === 2 && data.list instanceof Array && data.list.map((x) => x + 1).join() === "2,3";
  });
  await check("promises are ours", () => fetch("/data.json") instanceof Promise);
  await check("rejections", async () => {
    try { await fetch("http://["); } catch (e) { return e instanceof Error || `not an Error: ${Object.prototype.toString.call(e)}`; }
  });
  // Their data belongs to the page's part of the engine, which used to end the browser.
  await check("bodies made here", async () => {
    const texts = [await new Response("é1").text(), await new Request("/", { method: "POST", body: "é2" }).text(),
      await new Response(new Blob(["é3"])).text(), (await new Response("[4]").json())[0]];
    return texts.join() === "é1,é2,é3,4" || texts.join();
  });
  await check("copies of bodies", async () => {
    const response = new Response("one");
    const copy = response.clone();
    const loaded = await fetch("/data.json");
    const loadedCopy = loaded.clone();
    const texts = [await copy.text(), await response.text(), (await loadedCopy.json()).list[1], (await loaded.json()).list[0]];
    return texts.join() === "one,one,2,1" || texts.join();
  });
  await check("bodies in pieces", async () => {
    const pieces = [];
    for (const { body } of [new Response("one"), await fetch("/data.json"), new Response(new Blob(["three"]))]) {
      const reader = body.getReader();
      let text = "";
      for (let step; !(step = await reader.read()).done; ) {
        if (!(step.value instanceof Uint8Array)) return "not our Uint8Array";
        text += new TextDecoder().decode(step.value);
      }
      pieces.push(text);
    }
    return pieces.join() === 'one,{"list": [1, 2]},three' || pieces.join();
  });
  await check("array buffers", async () => new Uint8Array(await (await fetch("/data.json")).arrayBuffer()).length > 5);
  await check("animation frames and idle work", () => soon((resolve) => queueMicrotask(() => setTimeout(resolve, 0, true))));
  await check("eval is refused", () => {
    try { return eval("1 + 1") === 2 ? "ran" : "other"; } catch (e) { return e instanceof EvalError; }
  });
  await check("string timers do nothing", async () => {
    setTimeout("window.stringTimerRan = true; document.title = 'string timer'", 0);
    await soon((resolve) => setTimeout(resolve, 30));
    return document.title !== "string timer";
  });
  await check("shadow roots", () => {
    const host = document.createElement("div");
    const root = host.attachShadow({ mode: "closed" });
    root.innerHTML = "<em>x</em>";
    return root instanceof ShadowRoot && root.firstChild.textContent === "x" && root.host === host;
  });
  await check("frames", () => {
    const frame = document.getElementById("frame");
    return frame.contentDocument.body.textContent.trim() === "inner" && frame.contentWindow.parent !== undefined;
  });
  await check("handlers", () => {
    let ran = false;
    target.onpointermove = () => { ran = true; };
    target.dispatchEvent(new Event("pointermove"));
    target.onpointermove = null;
    return ran;
  });
  await check("many views survive collection", async () => {
    const kept = [];
    for (let i = 0; i < 5000; i++) {
      const made = document.createElement("div");
      made.number = i;
      made.style.top = "0";
      if (i % 10 === 0) kept.push(made);
    }
    document.getElementById("styled").onlyInDocument = { deep: [1] };
    document.dispatchEvent(new CustomEvent("dropped", { detail: {} }));
    const dropped = Array.from({ length: 100 }, () => new WeakRef(document.createElement("section")));
    // Calling deref() on the way would keep it alive.
    for (let round = 0; round < 40; round++) {
      // Enough that outlives the round to start a full collection.
      globalThis.garbage = Array.from({ length: 200000 }, (_, i) => ({ i }));
      await new Promise((resolve) => setTimeout(resolve, 0));
    }
    // A few may stay: a collection beneath a native function keeps whatever an old word on the stack points to.
    const left = dropped.filter((element) => element.deref()).length;
    if (left > 10) return `${left} of ${dropped.length} unused elements were never collected`;
    return document.getElementById("styled").onlyInDocument?.deep[0] === 1 && kept.every((made, i) => made.number === i * 10 && made instanceof HTMLDivElement);
  });

  await check("i18n", () => chrome.i18n.getMessage("greeting", ["you"]) === "Hello you, that is $1" && chrome.i18n.getMessage("missing") === "" && chrome.runtime.getManifest().name === "Test extension");
  await check("no host function is left", () => typeof __sanderlingHost === "undefined");
  await check("runtime.getURL", () => chrome.runtime.getURL("a/b.png") === `chrome-extension://${chrome.runtime.id}/a/b.png`);
  await check("storage", async () => {
    await chrome.storage.local.set({ a: [1, { b: "é" }], n: 1 });
    const { a, z } = await chrome.storage.local.get({ a: 0, z: "default" });
    await chrome.storage.local.remove("n");
    const all = await browser.storage.local.get();
    return a[1].b === "é" && z === "default" && !("n" in all) && a instanceof Array;
  });
  await check("storage callbacks", () => soon((resolve) => chrome.storage.local.get("a", (items) => resolve(items.a[0] === 1 && chrome.runtime.lastError === undefined))));
  await check("storage.onChanged", () => soon((resolve) => {
    chrome.storage.onChanged.addListener((changes, area) => {
      if (changes.count) resolve(area === "sync" && changes.count.newValue === 5 && changes.count.oldValue === undefined);
    });
    chrome.storage.sync.set({ count: 5 }).then(() => chrome.storage.sync.remove("count"));
  }));
  await check("storage quota", async () => {
    try { await chrome.storage.sync.set({ big: "x".repeat(9000) }); } catch (e) { return e instanceof Error && e.message.includes("quota"); }
  });
  await check("runtime.sendMessage", async () => (await chrome.runtime.sendMessage({ ping: 1 })).pong === 2);
  await check("sender", async () => {
    const { id, url, tab, frameId, documentId } = await chrome.runtime.sendMessage({ type: "sender" });
    return id === chrome.runtime.id && url === location.href && tab.url === url && tab.title === "Hostile" && frameId === 0 && documentId.length === 32;
  });
  await check("only for the extension's pages", async () => chrome.tabs === undefined && chrome.alarms === undefined && (await chrome.storage.session.get().then(() => false, () => true)));
  await check("runtime.sendMessage callback", () => soon((resolve) => chrome.runtime.sendMessage("other-extension", { ping: 1 }, {}, (answer) => resolve(answer === undefined && /Receiving end/.test(chrome.runtime.lastError?.message)))));
  chrome.runtime.onMessage.addListener((message, sender, reply) => {
    if (message.ask) setTimeout(() => reply({ title: document.title, asked: message.ask }), 1);
    return true;
  });
  await check("tabs.sendMessage from the background", async () => {
    const answer = await chrome.runtime.sendMessage({ type: "ask tab" });
    return (answer.title === "Hostile" && answer.asked === 3) || answer;
  });

  document.documentElement.setAttribute("data-results", JSON.stringify(results));
  document.dispatchEvent(new CustomEvent("from-world", { detail: { secret: "leak", run: () => "ran" } }));
  document.documentElement.setAttribute("data-done", "");
  setTimeout(() => { throw new Error("world error"); }, 0);
})();
