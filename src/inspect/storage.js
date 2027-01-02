// What the page and its site store: `localStorage`, `sessionStorage` and databases. The names and
// shapes are those of Chrome's protocol. What is added to them is said here.
//
// The values of databases belong to the page's own realm. They are only read, and what is found in
// them becomes text. Their methods can be ones that the page has replaced, so nothing here relies on
// what those say, and everything has an end.
{
  /** How long a database may take. The page can hold it for as long as it likes. */
  const PATIENCE = 5000;
  const MOST_ENTRIES = 1000;
  /** How much of a value is shown in a list, and how much of one at most, in characters. */
  const SHORT_VALUE = 500;
  const LONG_VALUE = 2_000_000;
  const DEEPEST = 40;

  const errorText = (error) => {
    const name = error?.name;
    const message = error?.message;
    return [name === "Error" ? "" : name, message].filter(Boolean).join(": ") || String(error);
  };

  /** The last call that uses databases. */
  let atWork = Promise.resolve();

  /** Adds a method whose errors say which kind they are. Those for databases wait for each other, so
   * that whoever changes something and then asks for it gets what is new. */
  const storageMethod = (name, method) => {
    const run = async (params) => {
      try {
        return await method(params);
      } catch (error) {
        throw new Error(errorText(error));
      }
    };
    methods[name] = async (params) => {
      checkOrigin(params);
      if (!name.startsWith("IndexedDB.")) return run(params);
      const work = atWork.then(() => run(params));
      atWork = work.catch(() => {});
      return work;
    };
  };

  function checkOrigin(params) {
    const { securityOrigin, storageKey } = params.storageId ?? params;
    const origin = securityOrigin ?? storageKey?.replace(/\/$/, "");
    if (origin !== undefined && origin !== location.origin && origin !== globalThis.origin) {
      throw new Error("Frame not found for the given storage id");
    }
  }

  // Values as text

  /** The name of a value's class. That of an object from the page's realm is only known by this. */
  function classOf(value) {
    if (Array.isArray(value)) return "Array";
    let name;
    try {
      name = Object.getPrototypeOf(value)?.constructor?.name;
    } catch {}
    return typeof name === "string" && name !== "" ? name.slice(0, 100) : "Object";
  }

  const isPlainName = (name) => /^[A-Za-z_$][\w$]*$/.test(name);
  const isByteView = (name) => /^(Big)?(Int|Uint|Float)\d+(Clamped)?Array$/.test(name);

  /** Writes a value like JSON, also with what JSON has no words for, such as `undefined`, `12n`,
   * `Date(…)` and `Map(2) {…}`. Stops after `limit` characters. */
  function describeValue(value, limit) {
    const parts = [];
    let left = limit;
    let isCut = false;
    const around = [];
    /** Returns whether there is room for more. */
    const write = (text) => {
      if (text.length > left) {
        parts.push(text.slice(0, left));
        left = 0;
        isCut = true;
        return false;
      }
      parts.push(text);
      left -= text.length;
      return true;
    };
    // Of what does not fit, only enough is escaped to see that.
    const quote = (text) => write(JSON.stringify(text.slice(0, left + 1)));
    const list = (open, close, items) => {
      if (!write(open)) return false;
      let isFirst = true;
      for (const item of items) {
        if (!isFirst && !write(", ")) return false;
        isFirst = false;
        if (!item()) return false;
      }
      return write(close);
    };
    const element = (value, i) => () => visit(value[i]);
    const hole = (count) => () => write(`<${count} empty>`);
    function* elements(value) {
      let i = 0;
      for (; i < value.length && i in value; i++) yield element(value, i);
      if (i === value.length) return;
      // Counting through a great length with little in it would take forever.
      for (const key of Object.keys(value)) {
        const at = Number(key);
        if (String(at >>> 0) !== key || at < i || at >= value.length) continue;
        if (at > i) yield hole(at - i);
        yield element(value, at);
        i = at + 1;
      }
      if (i < value.length) yield hole(value.length - i);
    }
    function* numbers(value) {
      for (let i = 0; i < value.length; i++) yield () => write(String(value[i]));
    }
    function* properties(value) {
      for (const key of Object.keys(value)) {
        yield () => (isPlainName(key) ? write(key) : quote(key)) && write(": ") && visit(value[key]);
      }
    }
    function* pairs(value) {
      for (const entry of value.entries()) {
        yield () => visit(entry[0]) && write(" => ") && visit(entry[1]);
      }
    }
    function* members(value) {
      for (const member of value.values()) yield () => visit(member);
    }
    const object = (value) => {
      const name = classOf(value);
      if (name === "Array") return list("[", "]", elements(value));
      if (name === "Date") {
        const time = Number(value.getTime());
        return write(Number.isNaN(time) ? "Date(invalid)" : `Date(${new Date(time).toISOString()})`);
      }
      if (name === "RegExp") return write(String(value));
      if (name === "Map") return list(`Map(${Number(value.size)}) {`, "}", pairs(value));
      if (name === "Set") return list(`Set(${Number(value.size)}) {`, "}", members(value));
      if (name.endsWith("ArrayBuffer")) return write(`${name}(${Number(value.byteLength)})`);
      if (name === "DataView") return write(`DataView(${Number(value.byteLength)})`);
      if (isByteView(name)) return list(`${name}(${Number(value.length)}) [`, "]", numbers(value));
      if (["Boolean", "Number", "String", "BigInt"].includes(name)) {
        return write(`${name}(`) && visit(value.valueOf()) && write(")");
      }
      if (name === "Blob" || name === "File") {
        const file = name === "File" ? `${JSON.stringify(value.name)}, ` : "";
        return write(`${name}(${file}${JSON.stringify(value.type)}, ${Number(value.size)} bytes)`);
      }
      if (/(Error|Exception)$/.test(name)) {
        return write(`${name}(`) && quote(String(value.message)) && write(")");
      }
      const keys = Object.keys(value);
      // Such as `CryptoKey`, which has no properties of its own.
      if (name !== "Object" && keys.length === 0) return write(`${name} {}`);
      return list(name === "Object" ? "{" : `${name} {`, "}", properties(value));
    };
    const visit = (value) => {
      if (typeof value === "string") return quote(value);
      if (typeof value === "bigint") return write(`${value}n`);
      if (Object.is(value, -0)) return write("-0");
      if (value === null || typeof value !== "object") return write(String(value));
      if (around.includes(value)) return write("<circular>");
      if (around.length >= DEEPEST) return write("…");
      around.push(value);
      let goesOn;
      try {
        goesOn = object(value);
      } catch (error) {
        goesOn = write(`<unreadable: ${errorText(error).slice(0, 200)}>`);
      }
      around.pop();
      return goesOn;
    };
    visit(value);
    return { text: parts.join("") + (isCut ? "…" : ""), isCut };
  }

  /** As `Runtime.RemoteObject`, but without an object to ask more of. `isCut` is added. */
  function remoteValue(value, limit) {
    const type = value === null ? "object" : typeof value;
    const { text, isCut } = describeValue(value, limit);
    const remote = { type, description: text, isCut };
    if (value === null) remote.subtype = "null";
    else if (type === "object") remote.className = classOf(value);
    else if (type === "string" && value.length <= limit) remote.value = value;
    else if (type === "boolean" || Number.isFinite(value)) remote.value = value;
    return remote;
  }

  // localStorage and sessionStorage

  const areaNames = { true: "localStorage", false: "sessionStorage" };

  /** Sites that may not store anything throw here. */
  const areaOf = (isLocal) => globalThis[areaNames[isLocal]];

  function* itemsOf(area) {
    for (let i = 0; i < area.length; i++) {
      const key = area.key(i);
      // Another page of the site may have changed it meanwhile.
      const value = key === null ? null : area.getItem(key);
      if (value !== null) yield [key, value];
    }
  }

  /** Whoever wants to hear of changes, and what was there at the last look. */
  const watching = { count: 0, timer: undefined, seen: undefined };
  /** So many changes are told of at once. The others wait for the next look. */
  const MOST_CHANGES = 500;

  function look(isFirst) {
    const seen = isFirst ? {} : watching.seen;
    let left = MOST_CHANGES;
    for (const isLocalStorage of [true, false]) {
      let items;
      try {
        items = new Map(itemsOf(areaOf(isLocalStorage)));
      } catch {
        continue;
      }
      const before = seen[isLocalStorage];
      if (!before) {
        seen[isLocalStorage] = items;
        continue;
      }
      const storageId = { securityOrigin: location.origin, storageKey: `${location.origin}/`, isLocalStorage };
      if (items.size === 0 && before.size > 0) {
        before.clear();
        emit("DOMStorage.domStorageItemsCleared", { storageId });
        continue;
      }
      for (const key of before.keys()) {
        if (left <= 0) break;
        if (items.has(key)) continue;
        left--;
        before.delete(key);
        emit("DOMStorage.domStorageItemRemoved", { storageId, key });
      }
      for (const [key, newValue] of items) {
        if (left <= 0) break;
        const oldValue = before.get(key);
        if (oldValue === newValue) continue;
        left--;
        before.set(key, newValue);
        if (oldValue === undefined) emit("DOMStorage.domStorageItemAdded", { storageId, key, newValue });
        else emit("DOMStorage.domStorageItemUpdated", { storageId, key, oldValue, newValue });
      }
    }
    watching.seen = seen;
  }

  function stopLooking() {
    clearInterval(watching.timer);
    watching.count = 0;
    watching.timer = watching.seen = undefined;
  }

  // The page's own changes fire no event in its own window, so this looks again and again. Each
  // `enable` needs a `disable`, as several may watch.
  methods["DOMStorage.enable"] = () => {
    if (watching.count++ > 0) return;
    look(true);
    watching.timer = setInterval(() => document.hidden || look(false), 1000);
  };
  methods["DOMStorage.disable"] = () => {
    if (watching.count <= 1) stopLooking();
    else watching.count--;
  };
  starters.push(stopLooking);
  stoppers.push(stopLooking);

  const changed = () => {
    if (watching.count > 0) look(false);
  };

  storageMethod("DOMStorage.getDOMStorageItems", ({ storageId }) => ({
    entries: [...itemsOf(areaOf(!!storageId.isLocalStorage))],
  }));
  storageMethod("DOMStorage.setDOMStorageItem", ({ storageId, key, value }) => {
    areaOf(!!storageId.isLocalStorage).setItem(key, value);
    changed();
  });
  storageMethod("DOMStorage.removeDOMStorageItem", ({ storageId, key }) => {
    areaOf(!!storageId.isLocalStorage).removeItem(key);
    changed();
  });
  storageMethod("DOMStorage.clear", ({ storageId }) => {
    areaOf(!!storageId.isLocalStorage).clear();
    changed();
  });

  // Databases

  /** Bytes as base64. The decoder also takes buffers of the page's realm, whose bytes cannot be had
   * otherwise. */
  function base64Of(bytes) {
    const text = new TextDecoder("x-user-defined").decode(bytes);
    return btoa(text.replace(/[\uf780-\uf7ff]/g, (c) => String.fromCharCode(c.charCodeAt(0) & 0xff)));
  }

  /** As `IndexedDB.Key`, for `keyOf` to read. Added are the type `binary`, and numbers as text where
   * JSON has none. */
  function encodeKey(key) {
    if (typeof key === "number") return { type: "number", number: Number.isFinite(key) ? key : String(key) };
    if (typeof key === "string") return { type: "string", string: key };
    if (Array.isArray(key)) return { type: "array", array: Array.from({ length: key.length }, (_, i) => encodeKey(key[i])) };
    if (classOf(key) === "Date") return { type: "date", date: Number(key.getTime()) };
    return { type: "binary", binary: base64Of(key) };
  }

  /** Two keys that are not the same have to look so, also those of bytes. */
  function remoteKey(key, encoded) {
    const remote = remoteValue(key, SHORT_VALUE);
    if (encoded.type === "binary") {
      const bytes = atob(encoded.binary.slice(0, SHORT_VALUE));
      const hex = Array.from(bytes, (c) => c.charCodeAt(0).toString(16).padStart(2, "0"));
      remote.description = `Binary(${hex.join("")})`;
    }
    return remote;
  }

  function keyOf({ type, number, string, date, array, binary }) {
    switch (type) {
      case "number": return Number(number);
      case "string": return string;
      case "date": return new Date(date);
      case "array": return array.map(keyOf);
      case "binary": return Uint8Array.from(atob(binary), (c) => c.charCodeAt(0)).buffer;
      default: throw new Error("Can not parse key.");
    }
  }

  function rangeOf({ lower, upper, lowerOpen = false, upperOpen = false }) {
    if (lower && upper) return IDBKeyRange.bound(keyOf(lower), keyOf(upper), lowerOpen, upperOpen);
    if (lower) return IDBKeyRange.lowerBound(keyOf(lower), lowerOpen);
    if (upper) return IDBKeyRange.upperBound(keyOf(upper), upperOpen);
    // Without a range, everything would be meant.
    throw new Error("Can not parse key range.");
  }

  const databases = () => {
    if (!globalThis.indexedDB) throw new Error("There are no databases here");
    return indexedDB.databases();
  };

  async function checkDatabase(name) {
    const known = await databases();
    if (!known.some((database) => database.name === name)) throw new Error("Could not find the database");
  }

  /** Opens a database that is there for as long as `work` takes. Never makes or changes one, and gives
   * way when the page wants to do that. */
  async function withDatabase(name, work) {
    await checkDatabase(name);
    let database, transaction, timer;
    let isOver = false;
    const close = () => {
      isOver = true;
      try {
        transaction?.abort();
      } catch {
        // It had come to its end.
      }
      database?.close();
    };
    const working = new Promise((resolve, reject) => {
      timer = setTimeout(() => {
        close();
        reject(new Error("The page keeps the database busy"));
      }, PATIENCE);
      const opening = indexedDB.open(name);
      // The page has deleted it just now. This takes back that it is made again.
      opening.onupgradeneeded = () => opening.transaction.abort();
      opening.onerror = (event) => {
        event.preventDefault();
        reject(opening.error?.name === "AbortError" ? new Error("Could not find the database") : opening.error);
      };
      opening.onsuccess = () => {
        database = opening.result;
        if (isOver) return database.close();
        database.onversionchange = () => {
          close();
          reject(new Error("The page is changing the database"));
        };
        const begin = (store, mode) => {
          if (!database.objectStoreNames.contains(store)) throw new Error("Could not find the object store");
          transaction = database.transaction(store, mode);
          transaction.onabort = () => reject(transaction.error ?? new Error("The page is changing the database"));
          return transaction.objectStore(store);
        };
        try {
          Promise.resolve(work(database, begin, () => transaction)).then(resolve, reject);
        } catch (error) {
          reject(error);
        }
      };
    });
    try {
      return await working;
    } finally {
      clearTimeout(timer);
      if (!isOver) {
        // What was read or written is complete by now.
        transaction = undefined;
        close();
      }
    }
  }

  const resultOf = (request) =>
    new Promise((resolve, reject) => {
      request.onsuccess = () => resolve(request.result);
      request.onerror = () => reject(request.error);
    });

  const encodePath = (path) => {
    if (path === null || path === undefined) return { type: "null" };
    if (typeof path === "string") return { type: "string", string: path };
    return { type: "array", array: Array.from({ length: path.length }, (_, i) => String(path[i])) };
  };

  storageMethod("IndexedDB.enable", () => {});
  storageMethod("IndexedDB.disable", () => {});

  storageMethod("IndexedDB.requestDatabaseNames", async () => ({
    databaseNames: (await databases()).map(({ name }) => name).sort(),
  }));

  storageMethod("IndexedDB.requestDatabase", ({ databaseName }) =>
    withDatabase(databaseName, (database, begin) => {
      const objectStores = [...database.objectStoreNames].map((name) => {
        const store = begin(name, "readonly");
        const indexes = [...store.indexNames].map((name) => {
          const { keyPath, unique, multiEntry } = store.index(name);
          return { name, keyPath: encodePath(keyPath), unique, multiEntry };
        });
        return { name, keyPath: encodePath(store.keyPath), autoIncrement: store.autoIncrement, indexes };
      });
      return { databaseWithObjectStores: { name: databaseName, version: database.version, objectStores } };
    }),
  );

  storageMethod("IndexedDB.getMetadata", ({ databaseName, objectStoreName }) =>
    withDatabase(databaseName, async (_, begin) => ({
      entriesCount: await resultOf(begin(objectStoreName, "readonly").count()),
    })),
  );

  // `valueSize` is added: how many characters of each value to return. So is `encodedKey`, the primary
  // key in the way that `deleteObjectStoreEntries` takes it.
  storageMethod("IndexedDB.requestData", ({ databaseName, objectStoreName, indexName, skipCount = 0, pageSize = 100, keyRange, valueSize = SHORT_VALUE }) =>
    withDatabase(databaseName, (_, begin) => new Promise((resolve, reject) => {
      const store = begin(objectStoreName, "readonly");
      const range = keyRange && rangeOf(keyRange);
      const request = (indexName ? store.index(indexName) : store).openCursor(range);
      const most = Math.min(Math.max(pageSize, 1), MOST_ENTRIES);
      const limit = Math.min(Math.max(valueSize, 1), LONG_VALUE);
      const entries = [];
      let toSkip = skipCount;
      request.onerror = () => reject(request.error);
      request.onsuccess = () => {
        try {
          const cursor = request.result;
          if (!cursor || entries.length === most) {
            return resolve({ objectStoreDataEntries: entries, hasMore: !!cursor });
          }
          if (toSkip > 0) {
            cursor.advance(toSkip);
            toSkip = 0;
            return;
          }
          const encodedKey = encodeKey(cursor.primaryKey);
          entries.push({
            key: remoteKey(cursor.key, encodeKey(cursor.key)),
            primaryKey: remoteKey(cursor.primaryKey, encodedKey),
            value: remoteValue(cursor.value, limit),
            encodedKey,
          });
          cursor.continue();
        } catch (error) {
          reject(error);
        }
      };
    })),
  );

  /** Changes an object store, and returns once that is written. */
  const change = ({ databaseName, objectStoreName }, act) =>
    withDatabase(databaseName, (_, begin, transaction) => new Promise((resolve, reject) => {
      const request = act(begin(objectStoreName, "readwrite"));
      request.onerror = () => reject(request.error);
      transaction().oncomplete = () => resolve({});
    }));

  storageMethod("IndexedDB.deleteObjectStoreEntries", (params) => {
    const range = rangeOf(params.keyRange ?? {});
    return change(params, (store) => store.delete(range));
  });
  storageMethod("IndexedDB.clearObjectStore", (params) => change(params, (store) => store.clear()));

  storageMethod("IndexedDB.deleteDatabase", async ({ databaseName }) => {
    await checkDatabase(databaseName);
    await new Promise((resolve, reject) => {
      const request = indexedDB.deleteDatabase(databaseName);
      request.onsuccess = resolve;
      request.onerror = () => reject(request.error);
      request.onblocked = () =>
        reject(new Error("The page still uses the database. It is deleted as soon as the page closes it"));
    });
    return {};
  });

  // Pages that came without encryption have no `caches`.
  storageMethod("CacheStorage.requestCacheNames", async () => {
    if (typeof globalThis.caches?.keys !== "function") {
      throw new Error("Only pages that came over an encrypted connection have cache storage");
    }
    const { origin } = location;
    const names = [...(await caches.keys())];
    return { caches: names.map((cacheName) => ({ cacheId: `${origin}|${cacheName}`, securityOrigin: origin, storageKey: `${origin}/`, cacheName })) };
  });
}
