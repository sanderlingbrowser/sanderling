// The part of `chrome` that a website sees if an extension wants to hear from it, which the
// extension says with `externally_connectable` in its manifest. It runs once in each such document,
// among the page's own scripts and before them.
"use strict";
(() => {
  const host = globalThis.__sanderlingHost;
  for (const name of ["Host", "Run", "Style", "Collect", "Frame", "Busy", "Shown"]) delete globalThis[`__sanderling${name}`];
  if (!host) return;
  const { JSON, Error, TypeError, Math, Date, Map, Object, console } = globalThis;

  const ask = async (extension, operation, fields = {}) =>
    JSON.parse(await host(JSON.stringify({ extension, request: { [operation]: fields } })));

  const makeEvent = () => {
    const listeners = new Set();
    return {
      event: {
        addListener: (listener) => void listeners.add(listener),
        removeListener: (listener) => void listeners.delete(listener),
        hasListener: (listener) => listeners.has(listener),
        hasListeners: () => listeners.size > 0,
      },
      fire(...args) {
        for (const listener of [...listeners]) {
          try {
            listener(...args);
          } catch (error) {
            console.error(error);
          }
        }
      },
    };
  };

  let lastError;
  const withError = (message, call) => {
    lastError = message ? { message } : undefined;
    try {
      call();
    } finally {
      lastError = undefined;
    }
  };
  const noReceiver = "Could not establish connection. Receiving end does not exist.";

  // By extension, the open ports by id.
  const ports = new Map();
  const listening = new Set();
  const listen = async (extension) => {
    if (listening.has(extension)) return;
    listening.add(extension);
    try {
      while (ports.get(extension).size) {
        for (const { type, port, message, error } of await ask(extension, "listen")) {
          const open = ports.get(extension).get(port);
          if (type === "port_message") open?.receive(message);
          if (type === "port_disconnect") open?.close(error);
        }
      }
    } catch {
      for (const open of [...ports.get(extension).values()]) open.close();
    }
    listening.delete(extension);
  };

  const checkId = (name, id) => {
    if (typeof id === "string" && /^[a-p]{32}$/.test(id)) return;
    throw new TypeError(
      typeof id === "string"
        ? `Error in invocation of runtime.${name}: Invalid extension id: '${id}'`
        : `chrome.runtime.${name}() called from a webpage must specify an Extension ID (string) for its first argument.`,
    );
  };

  const runtime = {
    sendMessage(extension, message, ...rest) {
      checkId("sendMessage", extension);
      const callback = rest.find((it) => typeof it === "function");
      const answer = ask(extension, "message", { message: message ?? null }).then(
        (result) => {
          if ("error" in result) throw new Error(result.error);
          return result.value;
        },
        () => {
          throw new Error(noReceiver);
        },
      );
      if (!callback) return answer;
      answer.then(
        (value) => callback(value),
        (error) => withError(error.message, callback),
      );
    },
    connect(extension, details) {
      checkId("connect", extension);
      const id = `${Date.now().toString(36)}-${Math.random().toString(36).slice(2)}`;
      const messages = makeEvent();
      const end = makeEvent();
      if (!ports.has(extension)) ports.set(extension, new Map());
      const open = ports.get(extension);
      const port = {
        name: String(details?.name ?? ""),
        onMessage: messages.event,
        onDisconnect: end.event,
        postMessage(message) {
          if (!open.has(id)) throw new Error("Attempting to use a disconnected port object");
          ask(extension, "port_message", { port: id, message: message ?? null }).catch(() => {});
        },
        disconnect() {
          if (open.delete(id)) ask(extension, "port_disconnect", { port: id }).catch(() => {});
        },
      };
      const close = (error) => {
        if (open.delete(id)) withError(error, () => end.fire(port));
      };
      open.set(id, { receive: (message) => messages.fire(message, port), close });
      ask(extension, "connect", { port: id, name: port.name, target: null }).then(
        () => listen(extension),
        () => close(noReceiver),
      );
      return port;
    },
  };
  Object.defineProperty(runtime, "lastError", { get: () => lastError, enumerable: true });
  addEventListener("pagehide", () => {
    for (const [extension, open] of ports) {
      if (open.size) ask(extension, "leave").catch(() => {});
      open.clear();
    }
  });

  const chrome = globalThis.chrome ?? {};
  chrome.runtime = runtime;
  Object.defineProperty(globalThis, "chrome", { value: chrome, writable: true, enumerable: true, configurable: true });
})();
