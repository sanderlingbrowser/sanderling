// Builds `chrome` and `browser` for one extension. It runs once in each document, before any of
// the extension's own scripts: in the isolated world of a content script, or in the extension's
// own page. The browser puts the details in place of the word on the last line.
"use strict";
((extension) => {
  const host = globalThis.__sanderlingHost;
  if (!host) return;
  const run = globalThis.__sanderlingRun;
  const style = globalThis.__sanderlingStyle;
  const collect = globalThis.__sanderlingCollect;
  delete globalThis.__sanderlingHost;
  delete globalThis.__sanderlingRun;
  delete globalThis.__sanderlingStyle;
  delete globalThis.__sanderlingCollect;
  delete globalThis.__sanderlingFrame;
  delete globalThis.__sanderlingBusy;
  delete globalThis.__sanderlingShown;

  // A script of the user's can only exchange messages with the extension, if that.
  const isUserScript = extension.context === "user";
  const isContentScript = isUserScript || extension.context === "content";
  // Some extensions, such as MetaMask, take what they do not use off the global object. What this
  // needs later stays in these. Making the interfaces takes time, which only pages spend, because
  // a page can have many frames with content scripts.
  const {
    document, location,
    Array, Date, Error, JSON, Map, Math, Number, Object, Promise, RegExp, Set, String, Symbol, TypeError, Uint8Array,
    addEventListener, clearTimeout, decodeURIComponent, dispatchEvent, encodeURIComponent, setTimeout, structuredClone,
  } = globalThis;
  const {
    BroadcastChannel, DOMException, Event: PageEvent, EventTarget, FileReader, MessageChannel, MessageEvent, Request, Response, URL,
    Uint32Array, XMLHttpRequest, btoa, crypto, indexedDB, navigator, performance, screen,
  } = isContentScript ? {} : globalThis;
  const console = isContentScript ? { error: (...args) => globalThis.console?.error(...args) } : globalThis.console;
  // Extensions made for Chrome look for its name, and take what they do not know for Firefox. So
  // they see it, with ours behind it, in their own pages and in the worlds of their content scripts.
  // Websites do not, and neither do servers. The version must be raised now and then: some
  // extensions want a recent one.
  if (!isUserScript) {
    const { navigator } = globalThis;
    const version = "159";
    const [, system = ""] = /\(([^)]*)\)/.exec(navigator.userAgent) ?? [];
    const place = system.replace(/; rv:[\d.]+/, "").replace(/Mac OS X [\d._]+/, "Mac OS X 10_15_7");
    const [, own = "0"] = /Sanderling\/(\S+)/.exec(navigator.userAgent) ?? [];
    const appVersion = `5.0 (${place}) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/${version}.0.0.0 Safari/537.36 Sanderling/${own}`;
    const brands = [{ brand: "Chromium", version }, { brand: "Sanderling", version: own.split(".")[0] }];
    const low = { brands, mobile: false, platform: /^Win/.test(place) ? "Windows" : /^Mac/.test(place) ? "macOS" : "Linux" };
    const high = { ...low, architecture: "", bitness: "64", model: "", platformVersion: "", uaFullVersion: `${version}.0.0.0`, fullVersionList: brands };
    const userAgentData = {
      ...low,
      getHighEntropyValues: async (hints) => Object.fromEntries(Object.entries(high).filter(([key]) => key in low || hints.includes(key))),
      toJSON: () => low,
    };
    const values = { userAgent: `Mozilla/${appVersion}`, appVersion, vendor: "Google Inc.", productSub: "20030107", userAgentData };
    for (const [name, value] of Object.entries(values)) {
      Object.defineProperty(Object.getPrototypeOf(navigator), name, { get: () => value, enumerable: true, configurable: true });
    }
  }
  // A sandboxed page has no part in the extension's powers.
  if (!isContentScript && globalThis.origin === "null") return;
  const isBackground = !isContentScript && location.pathname === `/${extension.background}`;
  const { manifest } = extension;
  const permissions = new Set(extension.permissions);
  const noReceiver = "Could not establish connection. Receiving end does not exist.";

  // An extension that has read or written large lists leaves much memory that it no longer needs.
  // Freeing it stops the scripts for a moment, so that waits until the lists are read or written.
  const breakLength = 1000;
  let lastUse = 0;
  let willCollect = false;
  let nextCollection = 0;
  const collectSoon = (operation) => {
    if (!isBackground) return;
    const time = performance.now();
    if (!lastUse || operation.startsWith("storage")) lastUse = time;
    if (willCollect) return;
    willCollect = true;
    const latest = Math.max(time, nextCollection) + 5 * breakLength;
    const check = () => {
      const now = performance.now();
      const start = Math.min(latest, Math.max(nextCollection, lastUse + breakLength));
      if (now < start) {
        setTimeout(check, start - now + 1);
        return;
      }
      willCollect = false;
      nextCollection = now + 15 * breakLength;
      collect();
    };
    setTimeout(check, breakLength);
  };

  const send = async (operation, fields = {}) => {
    collectSoon(operation);
    const request = JSON.stringify({ [operation]: fields });
    // While a page starts, its scripts often ask first and add the listener for the answer last.
    // So the browser hears of the listeners before it gets what the same script has asked.
    if (document.readyState !== "complete" && !/subscribe/.test(operation)) await null;
    let response;
    try {
      response = await host(request);
    } catch (reason) {
      throw new Error(String(reason));
    }
    return JSON.parse(response);
  };
  // Values that can be undefined travel as {} or { value }.
  const wrap = (value) => (value === undefined ? {} : { value });

  let lastError;
  // Chrome's functions return a promise, or call back if the last argument is a function.
  const answer = (promise, callback) => {
    if (typeof callback !== "function") return promise;
    promise.then(
      (value) => callback(value),
      (error) => {
        lastError = { message: error.message };
        try {
          callback();
        } finally {
          lastError = undefined;
        }
      },
    );
  };
  const splitCallback = (args) =>
    typeof args.at(-1) === "function" ? [args.slice(0, -1), args.at(-1)] : [args, undefined];

  // Functions that the browser carries out.
  const remote = (namespace, names) =>
    Object.fromEntries(
      names.map((name) => [
        name,
        (...all) => {
          const [args, callback] = splitCallback(all);
          const call = send("call", { api: `${namespace}.${name}`, args: args.map((arg) => arg ?? null) });
          return answer(call.then((result) => result.value), callback);
        },
      ]),
    );

  // `UrlFilter` of `chrome.events`.
  const matchesUrl = (filter, address) => {
    const url = URL.parse(address);
    if (!url) return false;
    const parts = { host: url.hostname, path: url.pathname, query: url.search.slice(1), url: url.href };
    return Object.entries(filter).every(([key, wanted]) => {
      if (key === "schemes") return wanted.includes(url.protocol.slice(0, -1));
      if (key === "ports") return wanted.flat().includes(Number(url.port || { "http:": 80, "https:": 443 }[url.protocol]));
      if (key === "originAndPathMatches") return new RegExp(wanted).test(url.origin + url.pathname);
      const [, part, how] = /^(host|path|query|url)(Contains|Equals|Prefix|Suffix|Matches)$/.exec(key) ?? [];
      const text = parts[part];
      switch (how) {
        // `.a.com` as a suffix or part also finds `a.com`.
        case "Contains": return (part === "host" ? `.${text}` : text).includes(wanted);
        case "Suffix": return (part === "host" && wanted[0] === "." ? `.${text}` : text).endsWith(wanted);
        case "Prefix": return text.startsWith(wanted);
        case "Equals": return text === wanted;
        case "Matches": return new RegExp(wanted).test(text);
        default: return true;
      }
    });
  };

  const events = new Map();
  class Event {
    #name;
    // Each with the filter that it was added with.
    #listeners = new Map();
    constructor(name) {
      this.#name = name;
      if (name) events.set(name, this);
    }
    addListener(listener, filter) {
      if (typeof listener !== "function") throw new TypeError("The listener must be a function.");
      if (this.#name && this.#listeners.size === 0) {
        send("subscribe", { event: this.#name }).catch(() => {});
        listen();
      }
      this.#listeners.set(listener, filter);
    }
    removeListener(listener) {
      if (!this.#listeners.delete(listener) || !this.#name || this.#listeners.size) return;
      send("unsubscribe", { event: this.#name }).catch(() => {});
    }
    hasListener(listener) {
      return this.#listeners.has(listener);
    }
    hasListeners() {
      return this.#listeners.size > 0;
    }
    static fire(event, ...args) {
      const results = [];
      for (const [listener, filter] of [...event.#listeners]) {
        try {
          if (Array.isArray(filter?.url) && !filter.url.some((f) => matchesUrl(f, args[0]?.url))) continue;
          results.push(listener(...args));
        } catch (error) {
          console.error(error);
        }
      }
      return results;
    }
    static resubscribe() {
      for (const [name, event] of events) {
        if (event.hasListeners()) send("subscribe", { event: name }).catch(() => {});
      }
    }
  }
  const eventsOf = (namespace, names) =>
    Object.fromEntries(names.map((name) => [name, new Event(`${namespace}.${name}`)]));

  // An event of `chrome.webRequest`. Each filter with its options is an event of its own for the
  // browser, so that requests which no listener wants stay on the network's threads.
  class RequestEvent {
    #name;
    #listeners = new Map();
    constructor(name) {
      this.#name = name;
    }
    addListener(listener, filter, options = []) {
      if (typeof listener !== "function") throw new TypeError("The listener must be a function.");
      if (!Array.isArray(filter?.urls)) throw new TypeError("The listener needs a filter with urls.");
      const isAuth = this.#name === "onAuthRequired";
      const isLater = isAuth && options.includes("asyncBlocking");
      const mayAnswer = permissions.has("webRequestBlocking") || (isAuth && permissions.has("webRequestAuthProvider"));
      if ((options.includes("blocking") || isLater) && !mayAnswer) {
        throw new Error("You do not have permission to use blocking webRequest listeners.");
      }
      const { urls, types, tabId } = filter;
      const name = `webRequest.${this.#name} ${JSON.stringify([{ urls, types, tabId }, [...options].sort()])}`;
      this.removeListener(listener);
      const event = events.get(name) ?? new Event(name);
      // Such a listener gets a function for its answer.
      const called = isLater ? (details) => new Promise((done) => listener(details, done)) : listener;
      event.addListener(called);
      this.#listeners.set(listener, [event, called]);
    }
    removeListener(listener) {
      const [event, called] = this.#listeners.get(listener) ?? [];
      event?.removeListener(called);
      this.#listeners.delete(listener);
    }
    hasListener(listener) {
      return this.#listeners.has(listener);
    }
    hasListeners() {
      return this.#listeners.size > 0;
    }
  }

  // Several listeners can have the same filter. The browser sorts out those that do not.
  const decide = async ({ id, name, details }) => {
    let results = Event.fire(events.get(name) ?? new Event(), details);
    // Firefox takes promises too, and some extensions are written for both.
    if (results.some((result) => typeof result?.then === "function")) {
      results = await Promise.all(results.map((result) => Promise.resolve(result).catch(console.error)));
    }
    results = results.filter((result) => result && typeof result === "object");
    if (!results.length) return send("no_reply", { id });
    const fetched = results.find((result) => result.fetched)?.fetched;
    if (fetched) return send("reply", { id, response: { value: fetched } });
    const value = {};
    for (const key of ["cancel", "redirectUrl", "requestHeaders", "responseHeaders", "authCredentials"]) {
      value[key] = results.find((result) => result[key])?.[key];
    }
    return send("reply", { id, response: { value } });
  };

  // Waits for the browser to have events for this document. Starts with the first listener or
  // port, so a script that never listens costs nothing.
  let listening = false;
  const listen = async () => {
    if (listening) return;
    listening = true;
    try {
      for (;;) {
        for (const event of await send("listen")) receive(event);
      }
    } catch {
      // The page is going away, or the extension was removed.
      listening = false;
    }
  };
  addEventListener("pageshow", (event) => {
    const isNeeded = canBeScripted || ports.size || [...events.values()].some((e) => e.hasListeners());
    if (!event.persisted || !isNeeded) return;
    Event.resubscribe();
    listen();
  });

  addEventListener("pagehide", () => {
    if (listening) send("leave").catch(() => {});
  });

  const receive = (event) => {
    switch (event.type) {
      case "event":
        Event.fire(events.get(event.name) ?? new Event(), ...event.args);
        if (event.name === "storage.onChanged") {
          const [changes, area] = event.args;
          if (areaEvents.has(area)) Event.fire(areaEvents.get(area), changes, area);
        }
        break;
      case "message":
        deliver(event);
        break;
      case "request":
        decide(event).catch(() => {});
        break;
      case "execute":
        execute(event);
        break;
      case "connect": {
        const port = makePort(event.port, event.name, event.sender);
        Event.fire(events.get(event.event) ?? new Event(), port);
        break;
      }
      case "port_message":
        ports.get(event.port)?.receive(event.message);
        break;
      case "port_disconnect":
        ports.get(event.port)?.close(event.error);
        break;
    }
  };

  // Carries out `chrome.scripting` for this document.
  const canBeScripted = isUserScript || isContentScript && (permissions.has("scripting") || manifest.manifest_version === 2);
  const styles = new Map();
  // False if in doubt.
  const isAllImportant = (css) =>
    !css.includes("/*") &&
    [...css.matchAll(/\{([^{}]*)\}/g)].every(([, block]) =>
      block.split(";").every((part) => !part.trim() || /!\s*important\s*$/i.test(part)),
    );
  const execute = async ({ id, action, scripts, css, inPage }) => {
    let result;
    try {
      switch (action) {
        case "executeScript":
          for (const { text, name, func, args } of scripts) {
            const call = `(${func}).apply(null, ${JSON.stringify(args)})`;
            if (func === undefined) result = run(text, name ?? "", inPage);
            else if (!inPage) result = run(call, "", false);
            // Only text comes out of the page's own world.
            else result = JSON.parse(run(`JSON.stringify(${call})`, "", true) ?? "null");
          }
          result = await result;
          break;
        case "insertCSS": {
          if (styles.has(css)) break;
          // Pages cannot see this one, and it reaches into shadow trees. Rules without
          // `!important` lose to the page's there, so they also need a place among those.
          style(css, true);
          const element = isAllImportant(css) ? null : document.createElement("style");
          if (element) {
            element.textContent = css;
            document.documentElement.append(element);
          }
          styles.set(css, element);
          break;
        }
        case "removeCSS":
          style(css, false);
          styles.get(css)?.remove();
          styles.delete(css);
          break;
      }
      result = JSON.stringify(result) === undefined ? null : result;
    } catch (error) {
      console.error(error);
      result = null;
    }
    send("executed", { id, result: result ?? null }).catch(() => {});
  };

  const deliver = ({ event, id, message, sender }) => {
    let answered = false;
    const reply = (value) => {
      if (answered) return;
      answered = true;
      send("reply", { id, response: wrap(value) }).catch(() => {});
    };
    const fail = (error) => {
      if (answered) return;
      answered = true;
      send("reply", { id, response: { error: String(error?.message ?? error) } }).catch(() => {});
    };
    const results = Event.fire(events.get(event) ?? new Event(), message, sender, reply);
    const promises = results.filter((result) => typeof result?.then === "function");
    for (const promise of promises) promise.then(reply, fail);
    if (!answered && !promises.length && !results.includes(true)) {
      answered = true;
      send("no_reply", { id }).catch(() => {});
    }
  };

  const ports = new Map();
  const makePort = (id, name, sender) => {
    const port = {
      name,
      sender,
      onMessage: new Event(),
      onDisconnect: new Event(),
      postMessage(message) {
        if (!ports.has(id)) throw new Error("Attempting to use a disconnected port object");
        send("port_message", { port: id, message: message ?? null }).catch(() => {});
      },
      disconnect() {
        if (ports.delete(id)) send("port_disconnect", { port: id }).catch(() => {});
      },
    };
    ports.set(id, {
      receive: (message) => Event.fire(port.onMessage, message, port),
      close: (error) => {
        ports.delete(id);
        lastError = error ? { message: error } : undefined;
        Event.fire(port.onDisconnect, port);
        lastError = undefined;
      },
    });
    return port;
  };
  const openPort = (name, open) => {
    // The id is chosen here, so that the caller can have the port right away.
    const id = `${Date.now().toString(36)}-${Math.random().toString(36).slice(2)}`;
    const port = makePort(id, name, undefined);
    open(id).catch((error) => ports.get(id)?.close(error.message));
    listen();
    return port;
  };

  const connect = (target, name) => openPort(name, (port) => send("connect", { port, name, target }));

  const { onMessage, onConnect } = eventsOf("runtime", ["onMessage", "onConnect"]);
  const isOptions = (value) =>
    value == null || (typeof value === "object" && Object.keys(value).every((key) => key === "includeTlsChannelId"));
  const response = (promise) =>
    promise.then((result) => {
      if ("error" in result) throw new Error(result.error);
      return result.value;
    });

  const runtime = {
    id: extension.id,
    getManifest: () => structuredClone(manifest),
    getURL: (path) =>
      `chrome-extension://${extension.id}/${String(path).replace(/^\/+/, "")}`,
    sendMessage(...all) {
      let [args, callback] = splitCallback(all);
      // sendMessage(message), sendMessage(message, options) or
      // sendMessage(extensionId, message, options). No id, or an empty one,
      // is the extension itself: webext-redux passes it that way.
      let target = null;
      if (
        args.length === 3 ||
        (args.length === 2 && (args[0] == null || typeof args[0] === "string") && !isOptions(args[1]))
      ) {
        [target, ...args] = args;
      }
      if (args.length === 0) throw new TypeError("sendMessage needs a message.");
      if (target && target !== extension.id) {
        return answer(Promise.reject(new Error(noReceiver)), callback);
      }
      return answer(response(send("message", { message: args[0] ?? null })), callback);
    },
    connect(...args) {
      // connect(extensionId, options) or connect(options).
      const target = args.length > 1 || typeof args[0] === "string" ? args.shift() : null;
      const name = args[0]?.name ?? "";
      if (target && target !== extension.id) return openPort(name, () => Promise.reject(new Error(noReceiver)));
      return connect(null, name);
    },
    onMessage,
    onConnect,
    PlatformOs: { MAC: "mac", WIN: "win", ANDROID: "android", CROS: "cros", LINUX: "linux", OPENBSD: "openbsd" },
    OnInstalledReason: { INSTALL: "install", UPDATE: "update", CHROME_UPDATE: "chrome_update", SHARED_MODULE_UPDATE: "shared_module_update" },
  };
  Object.defineProperty(runtime, "lastError", { get: () => lastError, enumerable: true });

  if (isUserScript) {
    if (extension.canSend) {
      const { id, getURL, sendMessage, connect } = runtime;
      const forScripts = { id, getURL, sendMessage, connect, onMessage, onConnect };
      Object.defineProperty(forScripts, "lastError", { get: () => lastError, enumerable: true });
      globalThis.chrome = { runtime: forScripts };
      globalThis.browser = globalThis.chrome;
    }
    listen();
    return;
  }

  // The messages are parsed on first use: most scripts never ask for one.
  let messages;
  const i18n = {
    getMessage(name, substitutions) {
      messages ??= JSON.parse(extension.messages);
      const values = [substitutions ?? []].flat().map(String);
      name = String(name).toLowerCase();
      const message = Object.hasOwn(messages, name) ? messages[name] : "";
      return message.replace(/\$(\$+|[1-9])/g, (_, what) =>
        what[0] === "$" ? what : (values[what - 1] ?? ""),
      );
    },
    getUILanguage: () => extension.language,
    getAcceptLanguages: (callback) => answer(Promise.resolve([extension.language]), callback),
  };

  const areaEvents = new Map();
  const makeStorage = () => {
    const onChanged = new Event("storage.onChanged");
    const storageArea = (area, properties) => {
      const areaChanged = new Event();
      const addListener = areaChanged.addListener.bind(areaChanged);
      areaChanged.addListener = (listener) => {
        // The browser knows only about the event for all areas.
        if (!onChanged.hasListeners()) onChanged.addListener(() => {});
        addListener(listener);
      };
      areaEvents.set(area, areaChanged);
      const call = (op, fields, callback) =>
        answer(send(`storage_${op}`, { area, ...fields }), callback);
      const callForNothing = (op, fields, callback) =>
        answer(send(`storage_${op}`, { area, ...fields }).then(() => {}), callback);
      const keyList = (keys) => (typeof keys === "string" ? [keys] : keys);
      return {
        get(keys, callback) {
          if (typeof keys === "function") [keys, callback] = [undefined, keys];
          const hasDefaults = keys != null && typeof keys === "object" && !Array.isArray(keys);
          const wanted = keys == null ? null : hasDefaults ? Object.keys(keys) : keyList(keys);
          const found = send("storage_get", { area, keys: wanted });
          return answer(hasDefaults ? found.then((f) => ({ ...keys, ...f })) : found, callback);
        },
        getKeys: (callback) => call("get_keys", {}, callback),
        getBytesInUse(keys, callback) {
          if (typeof keys === "function") [keys, callback] = [undefined, keys];
          return call("bytes_in_use", { keys: keys == null ? null : keyList(keys) }, callback);
        },
        set: (items, callback) => callForNothing("set", { items }, callback),
        remove: (keys, callback) => callForNothing("remove", { keys: keyList(keys) }, callback),
        clear: (callback) => callForNothing("clear", {}, callback),
        setAccessLevel: ({ accessLevel }, callback) => callForNothing("access_level", { level: accessLevel }, callback),
        onChanged: areaChanged,
        ...properties,
      };
    };
    return {
      local: storageArea("local", { QUOTA_BYTES: 10485760 }),
      sync: storageArea("sync", {
        QUOTA_BYTES: 102400,
        QUOTA_BYTES_PER_ITEM: 8192,
        MAX_ITEMS: 512,
        MAX_WRITE_OPERATIONS_PER_HOUR: 1800,
        MAX_WRITE_OPERATIONS_PER_MINUTE: 120,
      }),
      // As in Chrome, content scripts may not use this one unless the extension lets them.
      session: storageArea("session", { QUOTA_BYTES: 10485760 }),
      AccessLevel: { TRUSTED_CONTEXTS: "TRUSTED_CONTEXTS", TRUSTED_AND_UNTRUSTED_CONTEXTS: "TRUSTED_AND_UNTRUSTED_CONTEXTS" },
      managed: {
        // Nobody manages this browser.
        get: (...args) => answer(Promise.resolve({}), splitCallback(args)[1]),
        getKeys: (callback) => answer(Promise.resolve([]), callback),
        getBytesInUse: (...args) => answer(Promise.resolve(0), splitCallback(args)[1]),
        onChanged: new Event(),
      },
      onChanged,
    };
  };

  const chrome = { runtime, i18n, extension: { getURL: runtime.getURL, inIncognitoContext: false } };
  if (permissions.has("storage")) chrome.storage = makeStorage();

  // PAGES: content scripts get none of what follows, so that they start sooner.
  // Null if there is no offscreen page.
  const offscreenUrl = async () =>
    permissions.has("offscreen") ? (await send("call", { api: "offscreen.getUrl", args: [] })).value : null;

  // Functions that fail and events that never happen, for what Sanderling does not have. Without
  // them an extension that uses such a thing on the side would stop at its first mention.
  const stubs = (namespace, names, eventNames = []) => ({
    ...Object.fromEntries(
      names.map((name) => [
        name,
        (...args) =>
          answer(
            Promise.reject(new Error(`Sanderling does not support chrome.${namespace}.${name} yet.`)),
            splitCallback(args)[1],
          ),
      ]),
    ),
    ...Object.fromEntries(eventNames.map((name) => [name, new Event()])),
  });

  // The parts that come with a permission. The user can give some of them while this page is open.
  const addOptionalApis = () => {
    const needs = (permission, name = permission) => permissions.has(permission) && !(name in chrome);
    if (needs("alarms")) {
      const alarms = remote("alarms", ["create", "get", "getAll", "clear", "clearAll"]);
      chrome.alarms = {
        ...alarms,
        create: (...args) => (typeof args[0] === "string" ? alarms.create(...args) : alarms.create("", ...args)),
        ...eventsOf("alarms", ["onAlarm"]),
      };
    }
    if (needs("contextMenus")) {
      const { create, update, remove, removeAll } = remote("contextMenus", ["create", "update", "remove", "removeAll"]);
      const { onClicked } = eventsOf("contextMenus", ["onClicked"]);
      // The functions that background pages which are always open can give their items.
      const handlers = new Map();
      const handle = (id, handler) => {
        if (typeof handler !== "function") return;
        if (!handlers.size) onClicked.addListener((info, tab) => handlers.get(info.menuItemId)?.(info, tab));
        handlers.set(id, handler);
      };
      const enumeration = (names) => Object.fromEntries(names.map((name) => [name.toUpperCase(), name]));
      let nextId = 1;
      chrome.contextMenus = {
        create({ onclick, ...details }, callback) {
          const id = details.id ??= nextId++;
          handle(id, onclick);
          // Without a callback, Chrome only notes an error.
          answer(create(details), callback ?? (() => {}));
          return id;
        },
        update(id, { onclick, ...changes }, callback) {
          handle(id, onclick);
          return answer(update(id, changes), callback);
        },
        remove,
        removeAll,
        onClicked,
        ContextType: enumeration(["all", "page", "frame", "selection", "link", "editable", "image", "video", "audio", "launcher", "browser_action", "page_action", "action"]),
        ItemType: enumeration(["normal", "checkbox", "radio", "separator"]),
        ACTION_MENU_TOP_LEVEL_LIMIT: 6,
      };
    }
    if (needs("bookmarks")) {
      chrome.bookmarks = {
        ...remote("bookmarks", ["getTree", "getSubTree", "get", "getChildren", "getRecent", "search", "create", "update", "move", "remove", "removeTree"]),
        ...eventsOf("bookmarks", ["onCreated", "onRemoved", "onChanged", "onMoved", "onChildrenReordered", "onImportBegan", "onImportEnded"]),
        FolderType: { BOOKMARKS_BAR: "bookmarks-bar", OTHER: "other", MOBILE: "mobile", MANAGED: "managed" },
        MAX_WRITE_OPERATIONS_PER_HOUR: 1000000,
        MAX_SUSTAINED_WRITE_OPERATIONS_PER_MINUTE: 1000000,
      };
    }
    if (needs("cookies")) {
      chrome.cookies = {
        ...remote("cookies", ["get", "getAll", "set", "remove", "getAllCookieStores"]),
        ...eventsOf("cookies", ["onChanged"]),
        SameSiteStatus: { NO_RESTRICTION: "no_restriction", LAX: "lax", STRICT: "strict", UNSPECIFIED: "unspecified" },
        OnChangedCause: { EVICTED: "evicted", EXPIRED: "expired", EXPLICIT: "explicit", EXPIRED_OVERWRITE: "expired_overwrite", OVERWRITE: "overwrite" },
      };
    }
    if (needs("webNavigation")) {
      chrome.webNavigation = {
        ...remote("webNavigation", ["getFrame", "getAllFrames"]),
        ...eventsOf("webNavigation", ["onBeforeNavigate", "onCommitted", "onDOMContentLoaded", "onCompleted", "onErrorOccurred", "onCreatedNavigationTarget", "onReferenceFragmentUpdated", "onTabReplaced", "onHistoryStateUpdated"]),
      };
    }
    if (needs("webRequest")) {
      const names = ["onBeforeRequest", "onBeforeSendHeaders", "onSendHeaders", "onHeadersReceived", "onAuthRequired", "onResponseStarted", "onBeforeRedirect", "onCompleted", "onErrorOccurred"];
      const enumeration = (values) => Object.fromEntries(values.map((value) => [value.replace(/([a-z])([A-Z])/g, "$1_$2").toUpperCase(), value]));
      chrome.webRequest = {
        ...Object.fromEntries(names.map((name) => [name, new RequestEvent(name)])),
        // This never happens.
        onActionIgnored: new Event(),
        MAX_HANDLER_BEHAVIOR_CHANGED_CALLS_PER_10_MINUTES: 20,
        ResourceType: enumeration(["main_frame", "sub_frame", "stylesheet", "script", "image", "font", "object", "xmlhttprequest", "ping", "csp_report", "media", "websocket", "other"]),
        OnBeforeRequestOptions: enumeration(["blocking", "requestBody", "extraHeaders"]),
        OnBeforeSendHeadersOptions: enumeration(["requestHeaders", "blocking", "extraHeaders"]),
        OnSendHeadersOptions: enumeration(["requestHeaders", "extraHeaders"]),
        OnHeadersReceivedOptions: enumeration(["blocking", "responseHeaders", "extraHeaders"]),
        OnAuthRequiredOptions: enumeration(["responseHeaders", "blocking", "asyncBlocking", "extraHeaders"]),
        OnResponseStartedOptions: enumeration(["responseHeaders", "extraHeaders"]),
        OnBeforeRedirectOptions: enumeration(["responseHeaders", "extraHeaders"]),
        OnCompletedOptions: enumeration(["responseHeaders", "extraHeaders"]),
        // Decisions are not kept, so there is nothing to forget.
        handlerBehaviorChanged: (callback) => answer(Promise.resolve(), callback),
      };
    }
    if (needs("privacy")) {
      // Sanderling has none of these features, so they are off and nobody can turn them on.
      // Calls always work like this, and never go around a proxy.
      const off = (value) => ({
        get: (_, callback) => answer(Promise.resolve({ value, levelOfControl: "not_controllable" }), callback),
        set: (_, callback) => answer(Promise.resolve(), callback),
        clear: (_, callback) => answer(Promise.resolve(), callback),
        onChange: new Event(),
      });
      const settings = (names) => Object.fromEntries(names.map((name) => [name, off(false)]));
      chrome.privacy = {
        network: { ...settings(["networkPredictionEnabled"]), webRTCIPHandlingPolicy: off("default_public_interface_only") },
        services: settings(["alternateErrorPagesEnabled", "autofillAddressEnabled", "autofillCreditCardEnabled", "passwordSavingEnabled", "safeBrowsingEnabled", "searchSuggestEnabled", "spellingServiceEnabled", "translationServiceEnabled"]),
        websites: settings(["adMeasurementEnabled", "doNotTrackEnabled", "fledgeEnabled", "hyperlinkAuditingEnabled", "protectedContentEnabled", "relatedWebsiteSetsEnabled", "topicsEnabled"]),
        IPHandlingPolicy: { DEFAULT: "default", DEFAULT_PUBLIC_AND_PRIVATE_INTERFACES: "default_public_and_private_interfaces", DEFAULT_PUBLIC_INTERFACE_ONLY: "default_public_interface_only", DISABLE_NON_PROXIED_UDP: "disable_non_proxied_udp" },
      };
    }
    if (needs("proxy")) {
      const enumeration = (names) => Object.fromEntries(names.map((name) => [name.toUpperCase(), name]));
      chrome.proxy = {
        settings: { ...remote("proxy", ["get", "set", "clear"]), ...eventsOf("proxy", ["onChange"]) },
        ...eventsOf("proxy", ["onProxyError"]),
        Mode: enumeration(["direct", "auto_detect", "pac_script", "fixed_servers", "system"]),
        Scheme: enumeration(["http", "https", "quic", "socks4", "socks5"]),
      };
    }
    if (needs("idle")) {
      chrome.idle = {
        ...remote("idle", ["queryState", "setDetectionInterval"]),
        getAutoLockDelay: (callback) => answer(Promise.resolve(0), callback),
        ...eventsOf("idle", ["onStateChanged"]),
        IdleState: { ACTIVE: "active", IDLE: "idle", LOCKED: "locked" },
      };
    }
    if (needs("downloads")) {
      const download = async ({ url, filename, conflictAction, method = "GET", headers = [], body } = {}) => {
        const { href } = URL.parse(url) ?? {};
        if (!href) throw new Error("Invalid URL.");
        const options = JSON.stringify({ url: href, filename, conflictAction });
        // The browser's threads read what to send from this request.
        const through = `${runtime.getURL("_sanderling/download")}?${encodeURIComponent(options)}`;
        const all = headers.map(({ name, value }) => [name, value ?? ""]);
        const { value, error } = await (await pageFetch(through, { method, headers: all, body })).json();
        if (error) throw new Error(error);
        return value;
      };
      const enumeration = (names) => Object.fromEntries(names.map((name) => [name.toUpperCase(), name]));
      chrome.downloads = {
        ...stubs("downloads", ["pause", "resume", "getFileIcon", "acceptDanger", "setUiOptions"], ["onDeterminingFilename"]),
        ...remote("downloads", ["search", "erase", "cancel", "removeFile", "show", "open", "showDefaultFolder"]),
        ...eventsOf("downloads", ["onCreated", "onChanged", "onErased"]),
        download: (options, callback) => answer(download(options), callback),
        DangerType: enumeration(["file", "url", "content", "uncommon", "host", "unwanted", "safe", "accepted"]),
        FilenameConflictAction: enumeration(["uniquify", "overwrite", "prompt"]),
        State: enumeration(["in_progress", "interrupted", "complete"]),
      };
    }
    if (needs("notifications")) {
      const { create, update, clear, ...others } = remote("notifications", ["create", "update", "clear", "getAll", "getPermissionLevel"]);
      // The browser can read the extension's files, and pictures in the address itself.
      const withIcon = async ({ iconUrl, ...options }) => {
        if (iconUrl === undefined) return options;
        const base = isBackground ? runtime.getURL(extension.worker ?? "") : location.href;
        const { href, protocol } = new URL(iconUrl, base);
        if (protocol !== "blob:") return { ...options, iconUrl: href };
        const reader = new FileReader();
        const read = new Promise((done) => reader.addEventListener("loadend", done));
        reader.readAsDataURL(await (await fetch(href)).blob());
        await read;
        return { ...options, iconUrl: reader.result ?? "" };
      };
      const show = (call) => (...all) => {
        const [args, callback] = splitCallback(all);
        const options = args.pop();
        return answer(withIcon(options).then((options) => call(args[0] ?? "", options)), callback);
      };
      chrome.notifications = {
        create: show(create),
        update: show(update),
        clear,
        ...others,
        ...eventsOf("notifications", ["onClicked", "onButtonClicked", "onClosed", "onPermissionLevelChanged", "onShowSettings"]),
        TemplateType: { BASIC: "basic", IMAGE: "image", LIST: "list", PROGRESS: "progress" },
        PermissionLevel: { GRANTED: "granted", DENIED: "denied" },
      };
    }
    if (needs("sidePanel")) {
      chrome.sidePanel = {
        ...remote("sidePanel", ["setOptions", "getOptions", "setPanelBehavior", "getPanelBehavior", "getLayout", "open", "close"]),
        ...eventsOf("sidePanel", ["onOpened", "onClosed"]),
        Side: { LEFT: "left", RIGHT: "right" },
      };
    }
    const capitals = (names) => Object.fromEntries(names.map((name) => [name.toUpperCase(), name]));
    const missing = {
      gcm: [["register", "unregister", "send"], ["onMessage", "onMessagesDeleted", "onSendError"]],
      mdns: [["forceDiscovery"], ["onServiceList"]],
      printerProvider: [[], ["onGetPrintersRequested", "onGetUsbPrinterInfoRequested", "onGetCapabilityRequested", "onPrintRequested"]],
      identity: [["getAuthToken"], ["onSignInChanged"]],
      sessions: [["getRecentlyClosed", "getDevices", "restore"], ["onChanged"]],
      webAuthenticationProxy: [["attach", "detach", "completeCreateRequest", "completeGetRequest", "completeIsUvpaaRequest"], ["onCreateRequest", "onGetRequest", "onIsUvpaaRequest", "onRequestCanceled", "onRemoteSessionStateChange"]],
      tts: [["speak", "stop", "pause", "resume", "isSpeaking", "getVoices"]],
    };
    for (const [name, [functions, eventNames]] of Object.entries(missing)) {
      if (needs(name)) chrome[name] = stubs(name, functions, eventNames);
    }
    if (chrome.identity && !chrome.identity.getRedirectURL) {
      // Nobody is signed in to the browser itself, as in a Chrome without an account.
      const nothing = (value) => (...args) => answer(Promise.resolve(value), splitCallback(args)[1]);
      Object.assign(chrome.identity, {
        ...remote("identity", ["launchWebAuthFlow"]),
        getAccounts: nothing([]),
        removeCachedAuthToken: nothing(),
        clearAllCachedAuthTokens: nothing(),
        getProfileUserInfo: nothing({ email: "", id: "" }),
        getRedirectURL: (path = "") => `https://${extension.id}.chromiumapp.org/${String(path).replace(/^\//, "")}`,
        AccountStatus: { SYNC: "SYNC", ANY: "ANY" },
      });
    }
    if (needs("debugger")) {
      chrome.debugger = {
        ...remote("debugger", ["attach", "detach", "sendCommand", "getTargets"]),
        ...eventsOf("debugger", ["onEvent", "onDetach"]),
        DetachReason: { TARGET_CLOSED: "target_closed", CANCELED_BY_USER: "canceled_by_user" },
        TargetInfoType: { PAGE: "page", BACKGROUND_PAGE: "background_page", WORKER: "worker", OTHER: "other" },
      };
    }
    if (needs("tabGroups")) {
      chrome.tabGroups = {
        TAB_GROUP_ID_NONE: -1,
        ...remote("tabGroups", ["get", "query", "update", "move"]),
        ...eventsOf("tabGroups", ["onCreated", "onUpdated", "onRemoved", "onMoved"]),
        Color: capitals(["grey", "blue", "red", "yellow", "green", "pink", "purple", "cyan", "orange"]),
      };
    }
    if (needs("tabCapture")) {
      const capture = remote("tabCapture", ["getCapturedTabs", "getMediaStreamId"]);
      chrome.tabCapture = {
        ...capture,
        capture: (options, callback) => {
          const start = async () => {
            const chromeMediaSourceId = await capture.getMediaStreamId({});
            const wanted = (name) =>
              options?.[name] ? { mandatory: { ...options[`${name}Constraints`]?.mandatory, chromeMediaSource: "tab", chromeMediaSourceId } } : false;
            return navigator.mediaDevices.getUserMedia({ audio: wanted("audio"), video: wanted("video") });
          };
          return answer(start(), callback);
        },
        ...eventsOf("tabCapture", ["onStatusChanged"]),
        TabCaptureState: capitals(["pending", "active", "stopped", "error"]),
      };
    }
    // The user chooses. Resolves to the name for `getUserMedia`, which is empty for no.
    const { choose } = remote("mediaDevices", ["choose"]);
    const chosen = (name) => ({ mandatory: { chromeMediaSource: "desktop", chromeMediaSourceId: name } });
    if (globalThis.MediaDevices && location.protocol === "chrome-extension:") {
      // With tabs and their sound, which websites cannot have.
      MediaDevices.prototype.getDisplayMedia = async function getDisplayMedia(options = {}) {
        const wantsSound = Boolean(options.audio);
        const { id, audio } = await choose({ sources: ["tab", "window", "screen", ...(wantsSound ? ["audio"] : [])] });
        if (!id) throw new DOMException("Permission denied", "NotAllowedError");
        return this.getUserMedia({ video: chosen(id), audio: audio && chosen(id) });
      };
    }
    if (needs("desktopCapture")) {
      const { choose, cancel } = remote("desktopCapture", ["choose", "cancel"]);
      let last = 0;
      chrome.desktopCapture = {
        chooseDesktopMedia: (sources, ...rest) => {
          const callback = rest.find((arg) => typeof arg === "function");
          const number = ++last;
          answer(choose({ sources, number }), ({ id = "", audio = false } = {}) => callback?.(id, { canRequestAudioTrack: audio }));
          return number;
        },
        cancelChooseDesktopMedia: (number) => void cancel(number),
        DesktopCaptureSourceType: capitals(["screen", "window", "tab", "audio"]),
      };
    }
    if (needs("history")) {
      chrome.history = {
        ...remote("history", ["search", "getVisits", "addUrl", "deleteUrl", "deleteRange", "deleteAll"]),
        ...eventsOf("history", ["onVisited"]),
        onVisitRemoved: new Event(),
      };
    }
    if (needs("topSites")) chrome.topSites = remote("topSites", ["get"]);
    if (needs("browsingData")) {
      const { remove } = remote("browsingData", ["remove"]);
      const kinds = {
        Appcache: "appcache", Cache: "cache", CacheStorage: "cacheStorage", Cookies: "cookies", Downloads: "downloads", FileSystems: "fileSystems", FormData: "formData",
        History: "history", IndexedDB: "indexedDB", LocalStorage: "localStorage", Passwords: "passwords", PluginData: "pluginData", ServiceWorkers: "serviceWorkers", WebSQL: "webSQL",
      };
      const all = (value) => Object.fromEntries(Object.values(kinds).map((name) => [name, value]));
      chrome.browsingData = {
        remove,
        ...Object.fromEntries(Object.entries(kinds).map(([name, kind]) => [`remove${name}`, (options, callback) => remove(options, { [kind]: true }, ...(callback ? [callback] : []))])),
        settings: (callback) => answer(Promise.resolve({ options: { since: 0, originTypes: { unprotectedWeb: true } }, dataToRemove: all(false), dataRemovalPermitted: all(true) }), callback),
      };
    }
    if (needs("contentSettings")) {
      // What pages may do here without a question. Extensions cannot change it.
      const setting = (value) => ({
        ...stubs("contentSettings", ["set"]),
        get: (_, callback) => answer(Promise.resolve({ setting: value }), callback),
        clear: (_, callback) => answer(Promise.resolve(), callback),
        getResourceIdentifiers: (callback) => answer(Promise.resolve([]), callback),
      });
      const settings = (value, names) => Object.fromEntries(names.map((name) => [name, setting(value)]));
      chrome.contentSettings = {
        ...settings("allow", ["autoVerify", "cookies", "images", "javascript", "sound"]),
        ...settings("ask", ["automaticDownloads", "camera", "clipboard", "location", "microphone", "notifications"]),
        ...settings("block", ["fullscreen", "mouselock", "plugins", "popups", "unsandboxedPlugins"]),
      };
    }
    if (needs("search")) {
      chrome.search = { ...remote("search", ["query"]), Disposition: capitals(["CURRENT_TAB", "NEW_TAB", "NEW_WINDOW"]) };
    }
    // The one screen that the page knows of.
    const getScreens = async () => {
      const { width, height, availLeft = 0, availTop = 0, availWidth, availHeight, orientation } = screen;
      const dpi = 96 * devicePixelRatio;
      const area = { left: availLeft, top: availTop, width: availWidth, height: availHeight };
      const none = { left: 0, top: 0, right: 0, bottom: 0 };
      return [{
        id: "0", name: "", isPrimary: true, isInternal: false, isEnabled: true, isUnified: false, mirroringSourceId: "", mirroringDestinationIds: [],
        dpiX: dpi, dpiY: dpi, rotation: orientation?.angle ?? 0, bounds: { left: 0, top: 0, width, height }, workArea: area, overscan: none, modes: [],
        hasTouchSupport: false, hasAccelerometerSupport: false, availableDisplayZoomFactors: [], displayZoomFactor: 1,
      }];
    };
    if (permissions.has("system.display") && !chrome.system?.display) {
      (chrome.system ??= {}).display = {
        getInfo: (...args) =>
          answer(send("call", { api: "system.display.getInfo", args: [] }).then(getScreens), splitCallback(args)[1]),
        onDisplayChanged: new Event(),
      };
    }
    if (permissions.has("system.cpu") && !chrome.system?.cpu) {
      const describe = async () => {
        const { arch } = await runtime.getPlatformInfo();
        // How much each does is not told.
        const usage = { user: 0, kernel: 0, idle: 0, total: 0 };
        const numOfProcessors = navigator.hardwareConcurrency;
        return { archName: arch.replace("-", "_"), features: [], modelName: "", numOfProcessors, processors: Array.from({ length: numOfProcessors }, () => ({ usage })), temperatures: [] };
      };
      (chrome.system ??= {}).cpu = { getInfo: (callback) => answer(describe(), callback) };
    }
    if (permissions.has("system.memory") && !chrome.system?.memory) {
      // Rounded, as pages hear about it.
      const capacity = 8 * 2 ** 30;
      (chrome.system ??= {}).memory = { getInfo: (callback) => answer(Promise.resolve({ capacity, availableCapacity: capacity / 2 }), callback) };
    }
    if (permissions.has("system.storage") && !chrome.system?.storage) {
      (chrome.system ??= {}).storage = {
        ...stubs("system.storage", ["ejectDevice", "getAvailableCapacity"], ["onAttached", "onDetached"]),
        getInfo: (callback) => answer(Promise.resolve([]), callback),
      };
    }
    if (permissions.has("system.network") && !chrome.system?.network) {
      (chrome.system ??= {}).network = {
        // Which addresses this computer has in its network is not told.
        getNetworkInterfaces: (callback) => answer(Promise.resolve([]), callback),
      };
    }
    if (permissions.has("nativeMessaging") && !runtime.sendNativeMessage) {
      const check = (name) => {
        if (typeof name !== "string") throw new TypeError("The name of the native messaging host must be a string.");
      };
      runtime.connectNative = (name) => {
        check(name);
        return openPort("", (port) => send("connect_program", { port, name }));
      };
      runtime.sendNativeMessage = (name, message, callback) => {
        check(name);
        const asked = send("ask_program", { name, message: message ?? null });
        return answer(asked.then(({ value }) => value), callback);
      };
    }
    if (needs("power")) chrome.power = { requestKeepAwake() {}, releaseKeepAwake() {} };
    if (needs("offscreen")) {
      const { createDocument, closeDocument } = remote("offscreen", ["createDocument", "closeDocument"]);
      chrome.offscreen = {
        createDocument,
        closeDocument,
        hasDocument: (callback) => answer(offscreenUrl().then((url) => url !== null), callback),
        Reason: Object.fromEntries(["TESTING", "AUDIO_PLAYBACK", "IFRAME_SCRIPTING", "DOM_SCRAPING", "BLOBS", "DOM_PARSER", "USER_MEDIA", "DISPLAY_MEDIA", "WEB_RTC", "CLIPBOARD", "LOCAL_STORAGE", "WORKERS", "BATTERY_STATUS", "MATCH_MEDIA", "GEOLOCATION"].map((reason) => [reason, reason])),
      };
    }
    if (needs("fontSettings")) chrome.fontSettings = remote("fontSettings", ["getFontList"]);
    if (needs("scripting")) {
      const scripting = remote("scripting", ["executeScript", "insertCSS", "removeCSS", "registerContentScripts", "getRegisteredContentScripts", "unregisterContentScripts", "updateContentScripts"]);
      chrome.scripting = {
        ...scripting,
        executeScript: ({ func, function: oldName, ...details }, ...rest) => {
          func ??= oldName;
          return scripting.executeScript(func ? { ...details, func: String(func) } : details, ...rest);
        },
        ExecutionWorld: { ISOLATED: "ISOLATED", MAIN: "MAIN" },
      };
    }
    if (needs("userScripts")) {
      chrome.userScripts = {
        ...remote("userScripts", ["register", "getScripts", "update", "unregister", "configureWorld", "getWorldConfigurations", "resetWorldConfiguration", "execute"]),
        ExecutionWorld: { MAIN: "MAIN", USER_SCRIPT: "USER_SCRIPT" },
      };
    }
    if (needs("declarativeNetRequest") || needs("declarativeNetRequestWithHostAccess", "declarativeNetRequest")) {
      // As in `UPGRADE_SCHEME: "upgradeScheme"`.
      const names = (values) =>
        Object.fromEntries(values.map((value) => [value.replace(/[A-Z]/g, "_$&").toUpperCase(), value]));
      const types = ["main_frame", "sub_frame", "stylesheet", "script", "image", "font", "object", "xmlhttprequest", "ping", "csp_report", "media", "websocket", "webtransport", "webbundle", "other"];
      chrome.declarativeNetRequest = {
        ...remote("declarativeNetRequest", ["getDynamicRules", "updateDynamicRules", "getSessionRules", "updateSessionRules", "getEnabledRulesets", "updateEnabledRulesets", "getDisabledRuleIds", "updateStaticRules", "getAvailableStaticRuleCount", "isRegexSupported", "setExtensionActionOptions", "getMatchedRules"]),
        DYNAMIC_RULESET_ID: "_dynamic",
        SESSION_RULESET_ID: "_session",
        GUARANTEED_MINIMUM_STATIC_RULES: 30000,
        MAX_NUMBER_OF_DYNAMIC_RULES: 30000,
        MAX_NUMBER_OF_DYNAMIC_AND_SESSION_RULES: 30000,
        MAX_NUMBER_OF_SESSION_RULES: 30000,
        MAX_NUMBER_OF_UNSAFE_DYNAMIC_RULES: 5000,
        MAX_NUMBER_OF_UNSAFE_SESSION_RULES: 5000,
        MAX_NUMBER_OF_REGEX_RULES: 1000,
        MAX_NUMBER_OF_STATIC_RULESETS: 100,
        MAX_NUMBER_OF_ENABLED_STATIC_RULESETS: 50,
        MAX_GETMATCHEDRULES_CALLS_PER_INTERVAL: 20,
        GETMATCHEDRULES_QUOTA_INTERVAL: 10,
        ResourceType: names(types),
        RuleActionType: names(["block", "redirect", "allow", "upgradeScheme", "modifyHeaders", "allowAllRequests"]),
        HeaderOperation: names(["append", "set", "remove"]),
        DomainType: names(["firstParty", "thirdParty"]),
        RequestMethod: names(["connect", "delete", "get", "head", "options", "patch", "post", "put", "other"]),
        UnsupportedRegexReason: names(["syntaxError", "memoryLimitExceeded"]),
      };
    }
  };

  // Before the extension's scripts can change it.
  const pageFetch = globalThis.fetch;

  const addPageApis = () => {
    // Servo has none. Some define a class on top of it that they need only for sound, and would stop
    // at that.
    if (!isBackground && typeof AudioNode === "function" && !("AudioWorkletNode" in globalThis)) {
      const AudioWorkletNode = class AudioWorkletNode extends AudioNode {
        constructor() {
          throw new DOMException("Sanderling has no audio worklets yet.", "NotSupportedError");
        }
      };
      Object.defineProperty(globalThis, "AudioWorkletNode", { value: AudioWorkletNode, writable: true, configurable: true });
    }
    Object.assign(
      runtime,
      remote("runtime", ["getPlatformInfo", "openOptionsPage", "setUninstallURL", "reload", "requestUpdateCheck"]),
      eventsOf("runtime", ["onInstalled", "onStartup", "onSuspend", "onSuspendCanceled", "onUpdateAvailable", "onMessageExternal", "onConnectExternal", "onUserScriptMessage", "onUserScriptConnect"]),
    );
    // There is no list of the popups and tabs. This is mostly used to look for the offscreen page
    // and the side panel.
    const getPanels = async () => (permissions.has("sidePanel") ? (await send("call", { api: "runtime.getPanels", args: [] })).value : []);
    const getContexts = async (filter = {}) => {
      const context = (contextType, documentUrl, windowId = -1, contextId = documentUrl) => ({
        contextType, contextId, documentUrl, documentOrigin: runtime.getURL("").slice(0, -1),
        documentId: "", tabId: -1, windowId, frameId: contextType === "BACKGROUND" ? -1 : 0, incognito: false,
      });
      const contexts = [];
      if (extension.background) contexts.push(context("BACKGROUND", runtime.getURL(extension.worker ?? extension.background)));
      const offscreen = await offscreenUrl();
      if (offscreen) contexts.push(context("OFFSCREEN_DOCUMENT", offscreen));
      for (const { url, windowId, tab } of await getPanels()) {
        contexts.push(context("SIDE_PANEL", url, windowId, `side panel ${windowId} ${tab ?? ""}`));
      }
      // As in `contextTypes: ["TAB"]`, for each of the properties.
      const isWanted = (it) =>
        Object.entries(it).every(([name, value]) => !Array.isArray(filter?.[`${name}s`]) || filter[`${name}s`].includes(value));
      return contexts.filter(isWanted);
    };
    runtime.getContexts = (filter, callback) => answer(getContexts(filter), callback);
    runtime.ContextType = { TAB: "TAB", POPUP: "POPUP", BACKGROUND: "BACKGROUND", OFFSCREEN_DOCUMENT: "OFFSCREEN_DOCUMENT", SIDE_PANEL: "SIDE_PANEL" };
    chrome.management = {
      ...remote("management", ["getAll", "get"]),
      ...stubs("management", ["setEnabled", "uninstallSelf"], ["onInstalled", "onUninstalled", "onEnabled", "onDisabled"]),
      getPermissionWarningsById: (id, callback) => answer(Promise.resolve([]), callback),
      getPermissionWarningsByManifest: (manifest, callback) => answer(Promise.resolve([]), callback),
      ExtensionInstallType: { ADMIN: "admin", DEVELOPMENT: "development", NORMAL: "normal", SIDELOAD: "sideload", OTHER: "other" },
      getSelf: (callback) => {
        const { name, version, description = "", homepage_url = "", short_name = name } = manifest;
        const self = {
          id: extension.id, name, shortName: short_name, version, description, homepageUrl: homepage_url,
          permissions: [...permissions], hostPermissions: manifest.host_permissions ?? [], enabled: true, mayDisable: true, installType: "development", type: "extension",
          offlineEnabled: false, optionsUrl: "", isApp: false,
        };
        return answer(Promise.resolve(self), callback);
      },
    };
    Object.assign(
      chrome.extension,
      remote("extension", ["isAllowedFileSchemeAccess", "isAllowedIncognitoAccess"]),
      { getBackgroundPage: () => null, getViews: () => [] },
    );
    const WindowType = { NORMAL: "normal", POPUP: "popup", PANEL: "panel", APP: "app", DEVTOOLS: "devtools" };
    chrome.tabs = {
      TAB_ID_NONE: -1,
      TAB_INDEX_NONE: -1,
      MAX_CAPTURE_VISIBLE_TAB_CALLS_PER_SECOND: 2,
      TabStatus: { UNLOADED: "unloaded", LOADING: "loading", COMPLETE: "complete" },
      MutedInfoReason: { USER: "user", CAPTURE: "capture", EXTENSION: "extension" },
      WindowType,
      ZoomSettingsMode: { AUTOMATIC: "automatic", MANUAL: "manual", DISABLED: "disabled" },
      ZoomSettingsScope: { PER_ORIGIN: "per-origin", PER_TAB: "per-tab" },
      ...stubs("tabs", ["discard"]),
      setZoomSettings: (...all) => answer(Promise.resolve(), splitCallback(all)[1]),
      getZoomSettings: (...all) => answer(Promise.resolve({ mode: "automatic", scope: "per-tab", defaultZoomFactor: 1 }), splitCallback(all)[1]),
      ...remote("tabs", ["query", "get", "getCurrent", "create", "update", "remove", "move", "group", "ungroup", "reload", "highlight", "detectLanguage", "goBack", "goForward", "duplicate", "getZoom", "setZoom", "captureVisibleTab"]),
      ...eventsOf("tabs", ["onCreated", "onUpdated", "onActivated", "onRemoved", "onReplaced", "onMoved", "onAttached", "onDetached", "onHighlighted", "onZoomChange"]),
      sendMessage(tab, message, ...rest) {
        const [[options], callback] = splitCallback(rest);
        const target = { tab, frame: options?.frameId ?? null, document: options?.documentId ?? null };
        return answer(response(send("tab_message", { target, message: message ?? null })), callback);
      },
      connect: (tab, options) =>
        connect({ tab, frame: options?.frameId ?? null, document: options?.documentId ?? null }, options?.name ?? ""),
    };
    if (manifest.manifest_version === 2) {
      // What later became `chrome.scripting`. The tab may be left out.
      for (const name of ["executeScript", "insertCSS", "removeCSS"]) {
        chrome.tabs[name] = (...all) => {
          const [args, callback] = splitCallback(all);
          const { code, file, frameId, allFrames } = args.at(-1);
          const inject = async () => {
            const tabId = (args.length > 1 ? args[0] : null) ?? (await chrome.tabs.query({ active: true, currentWindow: true }))[0]?.id;
            const target = { tabId, allFrames: allFrames ?? false, frameIds: frameId == null || allFrames ? null : [frameId] };
            const source = file != null ? { files: [file] } : name === "executeScript" ? { code } : { css: code };
            const { value } = await send("call", { api: `scripting.${name}`, args: [{ target, ...source }] });
            return value?.map(({ result }) => result);
          };
          return answer(inject(), callback);
        };
      }
    }
    chrome.windows = {
      WINDOW_ID_NONE: -1,
      WINDOW_ID_CURRENT: -2,
      WindowType,
      WindowState: { NORMAL: "normal", MINIMIZED: "minimized", MAXIMIZED: "maximized", FULLSCREEN: "fullscreen", LOCKED_FULLSCREEN: "locked-fullscreen" },
      CreateType: { NORMAL: "normal", POPUP: "popup", PANEL: "panel" },
      onBoundsChanged: new Event(),
      ...remote("windows", ["get", "getCurrent", "getLastFocused", "getAll", "create", "update", "remove"]),
      ...eventsOf("windows", ["onCreated", "onRemoved", "onFocusChanged"]),
    };
    chrome.permissions = {
      ...remote("permissions", ["contains", "getAll", "remove"]),
      request(wanted, callback) {
        const ask = async () => {
          const { value } = await send("call", { api: "permissions.request", args: [wanted ?? null] });
          if (value) gained(wanted);
          return value;
        };
        return answer(ask(), callback);
      },
      ...eventsOf("permissions", ["onAdded", "onRemoved"]),
    };
    // Without the permission to read the clipboard, the user is asked, as in Chrome.
    if (globalThis.Clipboard) {
      const { readText } = Clipboard.prototype;
      Clipboard.prototype.readText = {
        async readText() {
          try {
            return await readText.call(this);
          } catch (error) {
            if (error?.name !== "NotAllowedError") throw error;
            const { value } = await send("call", { api: "clipboard.askToRead", args: [] });
            if (!value) throw error;
            return readText.call(this);
          }
        },
      }.readText;
    }
    const gained = (added) => {
      for (const name of added?.permissions ?? []) permissions.add(name);
      addOptionalApis();
    };
    // The functions stay, because the permission can come back. The browser refuses them.
    const lost = (removed) => {
      for (const name of removed?.permissions ?? []) permissions.delete(name);
    };
    if (manifest.optional_permissions?.length) {
      chrome.permissions.onAdded.addListener(gained);
      chrome.permissions.onRemoved.addListener(lost);
    }
    if (manifest.commands) {
      chrome.commands = { ...remote("commands", ["getAll"]), ...eventsOf("commands", ["onCommand"]) };
    }
    addOptionalApis();
    // The smallest that is sharp on a button, as a PNG.
    const pictureOf = (images) => {
      images.sort((a, b) => a.width - b.width);
      const image = images.find(({ width }) => width >= 32) ?? images.at(-1);
      const canvas = document.createElement("canvas");
      canvas.width = image.width;
      canvas.height = image.height;
      canvas.getContext("2d").putImageData(image, 0, 0);
      return canvas.toDataURL("image/png");
    };
    for (const key of ["action", "browser_action", "page_action"]) {
      if (!manifest[key]) continue;
      const namespace = key.replace(/_a/, "A");
      const action = remote("action", ["setIcon", "setTitle", "getTitle", "setBadgeText", "getBadgeText", "setBadgeBackgroundColor", "getBadgeBackgroundColor", "setBadgeTextColor", "setPopup", "getPopup", "enable", "disable", "isEnabled", "openPopup", "getUserSettings"]);
      const { setIcon } = action;
      chrome[namespace] = {
        ...action,
        setIcon: ({ imageData, path, ...details }, callback) => {
          const base = isBackground ? runtime.getURL(extension.worker ?? "") : location.href;
          const absolute = (path) => decodeURIComponent(new URL(path, base).pathname);
          if (typeof path === "string") details.path = absolute(path);
          else if (path) details.path = Object.fromEntries(Object.entries(path).map(([size, path]) => [size, absolute(path)]));
          const bySize = imageData instanceof ImageData ? [imageData] : Object.values(imageData ?? {});
          if (bySize.length) details.path = pictureOf(bySize);
          return setIcon(details, ...(callback ? [callback] : []));
        },
        onClicked: new Event("action.onClicked"),
        onUserSettingsChanged: new Event(),
      };
    }
  };

  // Servo has no locks. The browser grants these, among all pages of the extension.
  const addLocks = () => {
    let lastId = 0;
    const request = async (name, ...rest) => {
      const callback = rest.pop();
      const { mode = "exclusive", ifAvailable = false, steal = false, signal } = rest[0] ?? {};
      if (typeof callback !== "function") throw new TypeError("The last argument must be a function.");
      if (mode !== "exclusive" && mode !== "shared") throw new TypeError(`There is no lock mode “${mode}”.`);
      name = String(name);
      const isWrong = (steal && (ifAvailable || mode === "shared")) || (signal && (steal || ifAvailable));
      if (name.startsWith("-") || isWrong) throw new DOMException("These options do not go together.", "NotSupportedError");
      signal?.throwIfAborted();
      const id = ++lastId;
      const unlock = () => send("unlock", { id }).catch(() => {});
      // So that the browser hears when this page closes.
      listen();
      const asked = send("lock", { id, name, shared: mode === "shared", if_available: ifAvailable, steal });
      const aborted = new Promise((_, reject) => {
        signal?.addEventListener("abort", () => reject(signal.reason), { once: true });
      });
      try {
        const isGranted = await (signal ? Promise.race([asked, aborted]) : asked);
        return await callback(isGranted ? { name, mode } : null);
      } finally {
        unlock();
      }
    };
    Object.defineProperty(navigator, "locks", { value: { request, query: () => send("locks") }, configurable: true });
  };

  // Service workers draw their icons on this, and Servo has it switched off. A canvas that is not
  // in the page does the same.
  // The engine cannot play streams that scripts put together. Some extensions change the class at
  // their start without a look at whether it is there, so there is one that supports no type.
  const makeMediaSource = () => {
    class MediaSource extends EventTarget {
      static isTypeSupported() {
        return false;
      }
      constructor() {
        super();
        throw new DOMException("MediaSource is not supported", "NotSupportedError");
      }
    }
    Object.defineProperty(globalThis, "MediaSource", {
      value: MediaSource,
      writable: true,
      configurable: true,
    });
  };

  const makeOffscreenCanvas = () => {
    globalThis.OffscreenCanvas = function OffscreenCanvas(width, height) {
      const canvas = Object.assign(document.createElement("canvas"), { width, height });
      canvas.convertToBlob = ({ type, quality } = {}) =>
        new Promise((resolve, reject) => {
          const done = (blob) => (blob ? resolve(blob) : reject(new Error("The picture could not be encoded.")));
          canvas.toBlob(done, type, quality);
        });
      return canvas;
    };
  };

  // What a service worker has and a page does not.
  // Pages and the service worker, which are far apart here, talk through broadcast channels. Those
  // cannot carry ports, so each port that is sent gets a channel of its own.
  const channelPrefix = "_sanderling.worker.";
  const link = (port, name, isNew) => {
    const channel = new BroadcastChannel(name);
    const start = () => {
      port.onmessage = ({ data, ports }) => channel.postMessage(pack(data, ports));
    };
    channel.onmessage = ({ data }) => {
      if (data === "open") start();
      else port.postMessage(...unpack(data));
    };
    if (isNew) {
      start();
      channel.postMessage("open");
    }
  };
  // Puts something else in place of the ports in a message.
  const replacePorts = (value, replace) => {
    const seen = new Map();
    const visit = (value) => {
      const replacement = replace(value);
      if (replacement) return replacement;
      const isArray = Array.isArray(value);
      if (!isArray && Object.prototype.toString.call(value) !== "[object Object]") return value;
      if (seen.has(value)) return seen.get(value);
      const copy = isArray ? [] : {};
      seen.set(value, copy);
      for (const key of Object.keys(value)) copy[key] = visit(value[key]);
      return copy;
    };
    return visit(value);
  };
  const pack = (data, transfer) => {
    const ports = [...(transfer?.transfer ?? transfer ?? [])].filter((item) => item instanceof MessagePort);
    const names = ports.map((port) => {
      const name = channelPrefix + randomName();
      link(port, name, false);
      return name;
    });
    if (names.length) {
      data = replacePorts(data, (value) => {
        const index = ports.indexOf(value);
        return index < 0 ? undefined : { _sanderlingPort: names[index] };
      });
    }
    return { data, names };
  };
  const unpack = ({ data, names }) => {
    const ports = names.map((name) => {
      const { port1, port2 } = new MessageChannel();
      link(port1, name, true);
      return port2;
    });
    if (names.length) data = replacePorts(data, (value) => ports[names.indexOf(value?._sanderlingPort)]);
    return [data, ports];
  };
  const messageEvent = (packed, source) => {
    const [data, ports] = unpack(packed);
    const event = new MessageEvent("message", { data, origin });
    return Object.defineProperties(event, { source: { value: source }, ports: { value: ports } });
  };

  // `crypto.randomUUID` is only there in pages that count as safe, which a frame in a page without
  // https does not.
  const randomName = () => [...crypto.getRandomValues(new Uint32Array(4))].map((part) => part.toString(36)).join("-");

  // `navigator.serviceWorker`, for the other pages of an extension with a service worker.
  const addWorkerContainer = () => {
    const id = randomName();
    const channel = new BroadcastChannel(channelPrefix + id);
    // Until the worker, which may be asleep, asks for them.
    const waiting = [];
    const controller = Object.assign(new EventTarget(), {
      scriptURL: runtime.getURL(extension.worker),
      state: "activated",
      onstatechange: null,
      postMessage(message, transfer) {
        waiting.push(pack(message, transfer));
        send("wake_worker", { client: id }).catch(() => {});
      },
    });
    const registration = Object.assign(new EventTarget(), {
      active: controller,
      installing: null,
      waiting: null,
      scope: runtime.getURL(""),
      update: async () => registration,
      unregister: async () => false,
    });
    const container = Object.assign(new EventTarget(), {
      controller,
      ready: Promise.resolve(registration),
      onmessage: null,
      oncontrollerchange: null,
      startMessages() {},
      register: async () => registration,
      getRegistration: async () => registration,
      getRegistrations: async () => [registration],
    });
    channel.onmessage = ({ data }) => {
      if (data === "send") {
        for (const message of waiting.splice(0)) channel.postMessage(message);
        return;
      }
      if (!("names" in data)) return;
      const event = messageEvent(data, controller);
      container.dispatchEvent(event);
      container.onmessage?.(event);
    };
    Object.defineProperty(navigator, "serviceWorker", { value: container, configurable: true });
    // So that the worker knows this page.
    send("subscribe", { event: `_worker.client.${id}` }).catch(() => {});
    listen();
  };

  const windowPrototype = globalThis.Window.prototype;
  const fireInWorker = (event, more) => {
    const promises = [];
    Object.assign(event, { waitUntil: (promise) => promises.push(promise) }, more);
    dispatchEvent(event);
    // A window has no such property for the events that it does not know.
    if (!(`on${event.type}` in windowPrototype) && !Object.getOwnPropertyDescriptor(globalThis, `on${event.type}`)?.get) {
      try {
        globalThis[`on${event.type}`]?.(event);
      } catch (error) {
        console.error(error);
      }
    }
  };

  // The service worker's side.
  const addClients = () => {
    const channels = new Map();
    const channelOf = (client) => {
      let channel = channels.get(client.id);
      if (!channel) {
        channel = new BroadcastChannel(channelPrefix + client.id);
        channel.onmessage = ({ data }) => {
          if (typeof data === "object" && "names" in data) fireInWorker(messageEvent(data, client));
        };
        channels.set(client.id, channel);
      }
      return channel;
    };
    const makeClient = ({ id, url, frameType }) => ({
      id,
      url,
      type: "window",
      frameType: frameType ?? "top-level",
      focused: false,
      visibilityState: "visible",
      postMessage(message, transfer) {
        channelOf(this).postMessage(pack(message, transfer));
      },
      async focus() {
        return this;
      },
      navigate: async () => null,
    });
    const all = async () => (await send("clients")).map(makeClient);
    globalThis.clients = {
      claim: async () => {},
      matchAll: async ({ type = "window" } = {}) => (type === "window" || type === "all" ? all() : []),
      get: async (id) => (await all()).find((client) => client.id === id),
      openWindow: async (url) => {
        await chrome.tabs.create({ url: runtime.getURL(url) });
        return null;
      },
    };

    const messages = new Event("_worker.message");
    const fetches = new Event("_worker.fetch");
    const onWaiting = (client) => channelOf(makeClient(client)).postMessage("send");
    const listenFor = (type) => {
      if (type === "message") messages.addListener(onWaiting);
      if (type === "fetch") fetches.addListener(answerFetch);
    };
    const add = globalThis.addEventListener;
    globalThis.addEventListener = function (type, ...rest) {
      listenFor(type);
      return add.call(this ?? globalThis, type, ...rest);
    };
    add.call(globalThis, "load", () => {
      for (const type of ["message", "fetch"]) {
        // Some extensions close off what they do not use of the global object.
        try {
          if (typeof globalThis[`on${type}`] === "function") listenFor(type);
        } catch {}
      }
    });
  };

  const answerFetch = ({ url, method, headers, destination, isNavigation, clientId = "" }) => {
    const request = new Request(url, { method, headers: headers.map(({ name, value = "" }) => [name, value]) });
    Object.defineProperties(request, {
      // With the part after "#", which the constructor keeps and `url` does not lose.
      destination: { value: destination },
      mode: { value: isNavigation ? "navigate" : request.mode },
    });
    let answer;
    fireInWorker(new PageEvent("fetch"), {
      request,
      clientId: isNavigation ? "" : clientId,
      resultingClientId: "",
      preloadResponse: Promise.resolve(),
      respondWith: (response) => (answer ??= Promise.resolve(response)),
    });
    return answer?.then(async (response) => ({
      fetched: {
        status: response.status,
        headers: [...response.headers],
        body: toBase64(new Uint8Array(await response.arrayBuffer())),
      },
    }));
  };
  const toBase64 = (bytes) => {
    let text = "";
    for (let at = 0; at < bytes.length; at += 0x8000) text += String.fromCharCode(...bytes.subarray(at, at + 0x8000));
    return btoa(text);
  };

  // `caches`, which Servo does not have, kept in a database.
  const addCaches = () => {
    const finish = (request) =>
      new Promise((resolve, reject) => {
        request.onsuccess = () => resolve(request.result);
        request.onerror = () => reject(request.error);
      });
    let opened;
    const database = () => {
      opened ??= new Promise((resolve, reject) => {
        const request = indexedDB.open("_sanderling.caches", 1);
        request.onupgradeneeded = () => {
          request.result.createObjectStore("names", { autoIncrement: true }).createIndex("name", "name", { unique: true });
          const entries = request.result.createObjectStore("entries", { autoIncrement: true });
          entries.createIndex("cache", "cache");
          entries.createIndex("address", ["cache", "url"]);
        };
        request.onsuccess = () => resolve(request.result);
        request.onerror = () => reject(request.error);
      });
      return opened;
    };
    const store = async (name, mode) => (await database()).transaction(name, mode).objectStore(name);
    const addressOf = (request) => {
      const url = new URL(request instanceof Request ? request.url : request, location.href);
      url.hash = "";
      return url.href;
    };
    const withoutQuery = (url) => url.split("?")[0];
    const isGet = (request, options) =>
      !(request instanceof Request) || request.method === "GET" || options?.ignoreMethod;
    // The keys and values of what fits, in the order in which it was added.
    const find = async (entries, cache, request, options) => {
      if (request !== undefined && !isGet(request, options)) return [];
      const url = request === undefined ? undefined : addressOf(request);
      const isExact = url !== undefined && !options?.ignoreSearch;
      const index = entries.index(isExact ? "address" : "cache");
      const range = isExact ? [cache, url] : cache;
      const [keys, values] = await Promise.all([finish(index.getAllKeys(range)), finish(index.getAll(range))]);
      return keys
        .map((key, position) => ({ key, value: values[position] }))
        .filter(({ value }) => url === undefined || isExact || withoutQuery(value.url) === withoutQuery(url));
    };
    const toResponse = ({ url, status, statusText, headers, body }) => {
      const response = new Response([204, 205, 304].includes(status) ? null : body, { status, statusText, headers });
      return Object.defineProperty(response, "url", { value: url });
    };
    const makeCache = (name) => ({
      async match(request, options) {
        return (await this.matchAll(request, options))[0];
      },
      async matchAll(request, options) {
        const found = await find(await store("entries"), name, request, options);
        return found.map(({ value }) => toResponse(value));
      },
      async keys(request, options) {
        const found = await find(await store("entries"), name, request, options);
        return found.map(({ value }) => new Request(value.url));
      },
      async put(request, response) {
        const url = addressOf(request);
        if (!isGet(request) || !/^https?:|^chrome-extension:/.test(url)) {
          throw new TypeError("Only GET requests for web addresses can be kept.");
        }
        if (response.type === "opaque" || response.status === 206) {
          throw new TypeError("This response cannot be kept.");
        }
        const { status, statusText } = response;
        const value = { cache: name, url, status, statusText, headers: [...response.headers] };
        value.body = await response.arrayBuffer();
        const entries = await store("entries", "readwrite");
        for (const { key } of await find(entries, name, url)) entries.delete(key);
        await finish(entries.add(value));
      },
      async add(request) {
        await this.addAll([request]);
      },
      async addAll(requests) {
        const responses = await Promise.all(
          requests.map(async (request) => {
            const response = await globalThis.fetch(request);
            if (!response.ok) throw new TypeError(`The site answered with ${response.status}.`);
            return response;
          }),
        );
        await Promise.all(requests.map((request, index) => this.put(request, responses[index])));
      },
      async delete(request, options) {
        const entries = await store("entries", "readwrite");
        const found = await find(entries, name, request, options);
        await Promise.all(found.map(({ key }) => finish(entries.delete(key))));
        return found.length > 0;
      },
    });
    const names = async () => (await finish((await store("names")).getAll())).map(({ name }) => name);
    const caches = {
      async open(name) {
        name = String(name);
        const known = await store("names", "readwrite");
        if ((await finish(known.index("name").getKey(name))) === undefined) await finish(known.add({ name }));
        return makeCache(name);
      },
      has: async (name) => (await names()).includes(String(name)),
      keys: names,
      async delete(name) {
        name = String(name);
        const known = await store("names", "readwrite");
        const key = await finish(known.index("name").getKey(name));
        if (key === undefined) return false;
        await finish(known.delete(key));
        await makeCache(name).delete();
        return true;
      },
      async match(request, options) {
        for (const name of options?.cacheName === undefined ? await names() : [options.cacheName]) {
          const found = await makeCache(name).match(request, options);
          if (found) return found;
        }
      },
    };
    Object.defineProperty(globalThis, "caches", { value: caches, configurable: true });
  };

  // The background page of a service worker is a page, and scripts notice: they look for `window` or
  // `document` to find out where they run, and some put something of their own in their place.
  const leaveWindow = () => {
    const interfaces = [
      "Window", "Document", "HTMLDocument", "XMLDocument", "Node", "Element", "HTMLElement", "SVGElement", "MathMLElement", "Text", "Comment", "Attr",
      "CharacterData", "DocumentFragment", "ShadowRoot", "NodeList", "HTMLCollection", "NamedNodeMap", "DOMTokenList", "Range", "Selection",
      "HTMLCanvasElement", "HTMLImageElement", "HTMLVideoElement", "HTMLAudioElement", "HTMLMediaElement", "HTMLIFrameElement", "HTMLInputElement",
      "HTMLScriptElement", "HTMLStyleElement", "HTMLDivElement", "HTMLAnchorElement", "HTMLFormElement", "HTMLTemplateElement",
      "DOMParser", "XMLSerializer", "XPathEvaluator", "MutationObserver", "IntersectionObserver", "ResizeObserver", "CustomElementRegistry",
      "Image", "Audio", "Option", "XMLHttpRequest", "Storage", "AudioContext", "Navigator", "Location", "History", "Screen",
      "CSSRule", "CSSStyleDeclaration", "CSSStyleRule", "CSSStyleSheet", "CSSSupportsRule", "StyleSheet", "MediaQueryList", "UIEvent", "KeyboardEvent", "MouseEvent", "PointerEvent", "TouchEvent",
    ];
    const { Navigator, Location } = globalThis;
    const values = [
      "window", "document", "parent", "top", "frames", "opener", "frameElement", "localStorage", "sessionStorage", "alert", "confirm", "prompt", "print",
      "history", "screen", "customElements", "getComputedStyle", "getSelection", "matchMedia", "requestAnimationFrame", "cancelAnimationFrame",
      "innerWidth", "innerHeight", "outerWidth", "outerHeight", "scrollX", "scrollY", "pageXOffset", "pageYOffset", "scrollTo", "scrollBy", "scroll",
      "open", "focus", "blur", "visualViewport", "length", "name", "event", "external",
    ];
    for (const name of interfaces) {
      // The engine makes them when somebody asks for them, and only once.
      if (name in globalThis) delete globalThis[name];
    }
    for (const name of values) {
      delete globalThis[name];
      delete windowPrototype[name];
    }
    class WorkerGlobalScope {}
    class ServiceWorkerGlobalScope {}
    for (const [name, value] of Object.entries({ WorkerGlobalScope, ServiceWorkerGlobalScope, WorkerNavigator: Navigator, WorkerLocation: Location })) {
      if (name.endsWith("Scope")) Object.defineProperty(value, Symbol.hasInstance, { value: (it) => it === globalThis });
      Object.defineProperty(globalThis, name, { value, writable: true, configurable: true });
    }
    Object.defineProperty(globalThis, Symbol.toStringTag, { value: "ServiceWorkerGlobalScope", configurable: true });
  };

  const addWorkerApis = () => {
    globalThis.importScripts = (...urls) => {
      for (const url of urls) {
        const request = new XMLHttpRequest();
        request.open("GET", new URL(url, runtime.getURL(extension.worker ?? "")), false);
        request.send();
        const script = document.createElement("script");
        // As an attribute, because Servo ignores the property on a script without one.
        script.setAttribute("nonce", extension.nonce);
        script.textContent = `${request.responseText}\n//# sourceURL=${url}`;
        document.documentElement.append(script);
        script.remove();
      }
    };
    globalThis.skipWaiting = async () => {};
    if (extension.worker) {
      const worker = Object.assign(new EventTarget(), {
        scriptURL: runtime.getURL(extension.worker), state: "activated", onstatechange: null, postMessage() {},
      });
      globalThis.serviceWorker = worker;
      globalThis.registration = Object.assign(new EventTarget(), {
        active: worker,
        installing: null,
        waiting: null,
        onupdatefound: null,
        scope: runtime.getURL(""),
        updateViaCache: "imports",
        navigationPreload: { enable: async () => {}, disable: async () => {}, setHeaderValue: async () => {}, getState: async () => ({ enabled: false, headerValue: "true" }) },
        pushManager: {
          getSubscription: async () => null,
          permissionState: async () => "denied",
          subscribe: async () => {
            throw new DOMException("Sanderling has no push messages yet.", "NotAllowedError");
          },
        },
        showNotification: async () => {},
        getNotifications: async () => [],
        update: async () => globalThis.registration,
        unregister: async () => false,
      });
      addClients();
    }
    // The browser holds back events until the scripts have had the chance to listen for them.
    addEventListener("load", () => {
      for (const type of ["install", "activate"]) {
        // `addRoutes` only makes things faster, and see `protocol.rs` for what is asked at all.
        fireInWorker(new PageEvent(type), { addRoutes: async () => {} });
      }
      listen();
      send("ready").catch(() => {});
    });
  };

  // `webkitRequestFileSystem`, where recorders keep their films. See `files.rs`.
  const addFiles = () => {
    const files = runtime.getURL("_sanderling/files");
    const ask = async (name, path, more, body) => {
      const wish = JSON.stringify({ do: name, path, ...more });
      const response = await pageFetch(`${files}?${encodeURIComponent(wish)}`, { method: body ? "POST" : "GET", body });
      const kind = response.headers.get("x-kind");
      if (kind === "bytes") return response.blob();
      const { value, name: error, text } = await response.json();
      if (kind === "error") throw new DOMException(text, error);
      return value;
    };
    const tell = (promise, done, failed) =>
      void promise.then(
        (value) => typeof done === "function" && done(value),
        (error) => typeof failed === "function" && failed(error),
      );
    // An empty path is the folder itself.
    const within = (folder, path) => {
      const [root, ...names] = String(path).startsWith("/") ? [folder.split("/")[0]] : folder.split("/");
      for (const name of String(path).split("/")) {
        if (name === "..") names.pop();
        else if (name && name !== ".") names.push(name);
      }
      return [root, ...names].join("/");
    };
    const typeOf = (name) => {
      const types = { webm: "video/webm", mp4: "video/mp4", png: "image/png", jpg: "image/jpeg", jpeg: "image/jpeg", webp: "image/webp", gif: "image/gif", txt: "text/plain", html: "text/html", json: "application/json" };
      return types[name.split(".").at(-1).toLowerCase()] ?? "";
    };

    class FileWriter extends EventTarget {
      #path;
      constructor(path, length) {
        super();
        this.#path = path;
        Object.assign(this, { position: 0, length, readyState: 0, error: null });
        for (const name of ["writestart", "progress", "write", "writeend", "error", "abort"]) this[`on${name}`] = null;
      }
      #fire(type, loaded, total) {
        const event = new ProgressEvent(type, { lengthComputable: true, loaded, total });
        this.dispatchEvent(event);
        this[`on${type}`]?.(event);
      }
      #change(total, work) {
        if (this.readyState === 1) throw new DOMException("The writer is busy.", "InvalidStateError");
        this.readyState = 1;
        this.error = null;
        const run = async () => {
          await null;
          this.#fire("writestart", 0, total);
          try {
            this.length = (await work()).size;
            this.#fire("progress", total, total);
            this.readyState = 2;
            this.#fire("write", total, total);
          } catch (error) {
            this.error = error;
            this.readyState = 2;
            this.#fire("error", 0, total);
          }
          this.#fire("writeend", total, total);
        };
        // What a listener throws is the page's own.
        run().catch(reportError);
      }
      write(data) {
        if (!(data instanceof Blob)) throw new TypeError("parameter 1 is not of type 'Blob'.");
        const { position } = this;
        this.#change(data.size, async () => {
          const result = await ask("write", this.#path, { position }, data);
          this.position = position + data.size;
          return result;
        });
      }
      truncate(size) {
        this.#change(0, async () => {
          const result = await ask("cut", this.#path, { position: Math.max(0, Number(size) || 0) });
          this.position = Math.min(this.position, result.size);
          return result;
        });
      }
      seek(offset) {
        if (this.readyState === 1) throw new DOMException("The writer is busy.", "InvalidStateError");
        const from = offset < 0 ? this.length + offset : offset;
        this.position = Math.min(Math.max(0, Math.trunc(from) || 0), this.length);
      }
      abort() {}
    }

    class Entry {
      #path;
      constructor(path, isDirectory) {
        this.#path = path;
        this.isDirectory = isDirectory;
        this.isFile = !isDirectory;
        this.name = path.split("/").slice(1).at(-1) ?? "";
        this.fullPath = `/${path.split("/").slice(1).join("/")}`;
      }
      static pathOf = (entry) => entry.#path;
      get filesystem() {
        return systemOf(this.#path.split("/")[0]);
      }
      toURL() {
        const [root, ...names] = this.#path.split("/");
        return `filesystem:${runtime.getURL("")}${root}/${names.map((name) => encodeURI(name).replace(/[?#]/g, encodeURIComponent)).join("/")}`;
      }
      getMetadata(done, failed) {
        const about = async () => {
          const { size, modified } = await ask("about", this.#path);
          return { size, modificationTime: new Date(modified) };
        };
        tell(about(), done, failed);
      }
      remove(done, failed) {
        tell(ask("remove", this.#path).then(() => {}), done, failed);
      }
      getParent(done, failed) {
        const names = this.#path.split("/");
        tell(Promise.resolve(new DirectoryEntry(names.length > 1 ? names.slice(0, -1).join("/") : this.#path, true)), done, failed);
      }
      moveTo(folder, name, done, failed) {
        this.#put("move", folder, name, done, failed);
      }
      copyTo(folder, name, done, failed) {
        this.#put("copy", folder, name, done, failed);
      }
      #put(how, folder, name, done, failed) {
        const put = async () => entryOf(await ask(how, this.#path, { to: `${folder.#path}/${name ?? this.name}` }));
        tell(put(), done, failed);
      }
    }
    class FileEntry extends Entry {
      file(done, failed) {
        const path = Entry.pathOf(this);
        const read = async () => {
          const { modified } = await ask("about", path);
          return new File([await ask("read", path)], this.name, { type: typeOf(this.name), lastModified: modified });
        };
        tell(read(), done, failed);
      }
      createWriter(done, failed) {
        const path = Entry.pathOf(this);
        tell(ask("about", path).then(({ size }) => new FileWriter(path, size)), done, failed);
      }
    }
    class DirectoryEntry extends Entry {
      #get(path, options, directory, done, failed) {
        const { create = false, exclusive = false } = options ?? {};
        const wish = { create: Boolean(create), exclusive: Boolean(exclusive), directory };
        tell(ask("get", within(Entry.pathOf(this), path ?? ""), wish).then(entryOf), done, failed);
      }
      getFile(path, options, done, failed) {
        this.#get(path, options, false, done, failed);
      }
      getDirectory(path, options, done, failed) {
        this.#get(path, options, true, done, failed);
      }
      createReader() {
        let isRead = false;
        // All at once, and then an empty list for the end.
        const read = async () => {
          if (isRead) return [];
          isRead = true;
          return (await ask("list", Entry.pathOf(this))).map(entryOf);
        };
        return { readEntries: (done, failed) => tell(read(), done, failed) };
      }
      removeRecursively(done, failed) {
        tell(ask("remove", Entry.pathOf(this), { recursive: true }).then(() => {}), done, failed);
      }
    }
    const entryOf = ({ path, directory }) => new (directory ? DirectoryEntry : FileEntry)(path, directory);
    const systems = {};
    const systemOf = (root) =>
      (systems[root] ??= {
        name: `${runtime.getURL("").slice(0, -1).replace("://", "_")}_0:${root === "persistent" ? "Persistent" : "Temporary"}`,
        root: new DirectoryEntry(root, true),
      });
    const quota = {
      queryUsageAndQuota: (done) => tell(navigator.storage.estimate().then(({ usage = 0, quota = 2 ** 33 }) => [usage, quota]), (both) => done?.(...both)),
      requestQuota: (bytes, done) => tell(Promise.resolve(bytes), done),
    };
    Object.assign(globalThis, {
      TEMPORARY: 0,
      PERSISTENT: 1,
      webkitRequestFileSystem: (type, size, done, failed) => tell(Promise.resolve(systemOf(Number(type) === 1 ? "persistent" : "temporary")), done, failed),
      webkitResolveLocalFileSystemURL: (url, done, failed) => {
        const find = async () => {
          const start = `filesystem:${runtime.getURL("")}`;
          if (!String(url).startsWith(start)) throw new DOMException("The URL is not one of these files.", "EncodingError");
          return entryOf(await ask("about", decodeURIComponent(String(url).slice(start.length)).replace(/\/$/, "")));
        };
        tell(find(), done, failed);
      },
    });
    for (const name of ["webkitPersistentStorage", "webkitTemporaryStorage"]) {
      Object.defineProperty(navigator, name, { value: quota, configurable: true });
    }
  };

  // The page of the button opens as small as can be, and the browser then gives it the size of its
  // content, which takes a moment. In Chrome it has that size as soon as a script asks for one.
  // Cookie-Editor, for example, would else fit itself into the smallest view for good.
  const tellSizeEarly = () => {
    const [smallest, widest, highest] = [26, 800, 600];
    const own = (object, name) => Object.getOwnPropertyDescriptor(object, name);
    const [width, height] = [own(globalThis, "innerWidth"), own(globalThis, "innerHeight")];
    if (!width?.get || !height?.get || globalThis.top !== globalThis) return;
    const isSmallest = () => width.get.call(globalThis) <= smallest && height.get.call(globalThis) <= smallest;
    if (!isSmallest()) return;
    const measure = () => {
      const page = document.documentElement;
      // The same as in popup.rs.
      if (!page.style.width) {
        page.style.width = "min-content";
        page.style.outline = "1px solid #8888";
        page.style.outlineOffset = "-1px";
      }
      return page.getBoundingClientRect();
    };
    const tell = (object, name, side, most, isIt) => {
      const usual = own(object, name);
      if (!usual?.get) return;
      Object.defineProperty(object, name, {
        ...usual,
        get() {
          const value = usual.get.call(this);
          if (!isIt(this) || !document.body) return value;
          if (!isSmallest()) {
            Object.defineProperty(object, name, usual);
            return value;
          }
          return Math.min(most, Math.max(value, Math.ceil(measure()[side])));
        },
      });
    };
    const isWindow = () => true;
    const isPage = (element) => element === document.documentElement;
    tell(globalThis, "innerWidth", "width", widest, isWindow);
    tell(globalThis, "innerHeight", "height", highest, isWindow);
    tell(globalThis.Element.prototype, "clientWidth", "width", widest, isPage);
    tell(globalThis.Element.prototype, "clientHeight", "height", highest, isPage);
  };

  addPageApis();
  if (!isBackground) tellSizeEarly();
  if (!(isBackground && extension.worker)) addFiles();
  if (!navigator.locks) addLocks();
  if (!globalThis.caches) addCaches();
  if (!isBackground && extension.worker) addWorkerContainer();
  if (!globalThis.OffscreenCanvas) makeOffscreenCanvas();
  if (!globalThis.MediaSource) makeMediaSource();
  if (isBackground) addWorkerApis();
  if (isBackground && extension.worker) leaveWindow();
  // END OF PAGES

  if (isContentScript) chrome.dom = { openOrClosedShadowRoot: (element) => element.shadowRoot };
  if (canBeScripted) listen();

  const define = (name, value) =>
    Object.defineProperty(globalThis, name, { value, configurable: true, writable: true });
  define("chrome", chrome);
  define("browser", chrome);
  // Extensions expect these in every browser that they run in, and Servo has none.
  if (!globalThis.requestIdleCallback) {
    define("requestIdleCallback", (callback) =>
      setTimeout(() => {
        const start = Date.now();
        callback({ didTimeout: false, timeRemaining: () => Math.max(0, 50 - (Date.now() - start)) });
      }, 1));
    define("cancelIdleCallback", (id) => clearTimeout(id));
  }
})(__EXTENSION__);
