// Runs scripts in the page's own world and in others: `Runtime.*`, and what of `Page.*` belongs to
// it. The worlds cannot read each other's objects. So each has an agent, which keeps the objects
// that a program knows by number, and talks to this one in texts only. See `inspector_agent.rs` in
// the engine's script crate.

/** This runs in the other worlds, from its text. It must not use anything from outside. In the
 * page's world it keeps what it needs before the page can change it, if it starts first. */
function makeAgent() {
  const { apply, ownKeys, getOwnPropertyDescriptor, getPrototypeOf } = Reflect;
  const { parse, stringify } = JSON;
  const { create, is, defineProperty, keys: keysOf } = Object;
  const { isArray } = Array;
  const { isView } = ArrayBuffer;
  const NativePromise = Promise;
  const { then } = Promise.prototype;
  const resolve = Promise.resolve.bind(Promise);
  const toText = Function.prototype.toString;
  const NativeError = Error;
  const NativeString = String;
  const bigText = BigInt.prototype.toString;
  const symbolText = Symbol.prototype.toString;
  const getter = (prototype, name) => getOwnPropertyDescriptor(prototype, name)?.get;
  const nodeType = getter(Node.prototype, "nodeType");
  const nodeName = getter(Node.prototype, "nodeName");
  const brands = [
    ["map", getter(Map.prototype, "size")],
    ["set", getter(Set.prototype, "size")],
    ["arraybuffer", getter(ArrayBuffer.prototype, "byteLength")],
    ["date", Date.prototype.getTime],
    ["regexp", getter(RegExp.prototype, "source")],
  ];
  const objects = new Map();
  const { get: getObject, set: setObject, delete: dropObject, forEach } = Map.prototype;
  const { join, push } = Array.prototype;
  const { split, startsWith, slice, includes, lastIndexOf } = String.prototype;
  const MOST_LEVELS = 1000;

  let run;
  let tell;
  let last = 0;

  /** Neither these nor `list` have a `toJSON` that the page could have added. */
  const object = (from) => {
    const made = create(null);
    for (const key in from) if (from[key] !== undefined) made[key] = from[key];
    return made;
  };
  const list = () => {
    const made = [];
    defineProperty(made, "toJSON", { value: undefined });
    return made;
  };
  const add = (array, value) => defineProperty(array, array.length, {
    value, enumerable: true, configurable: true, writable: true,
  });

  const passes = (test, value) => {
    try {
      apply(test, value, []);
      return true;
    } catch {
      return false;
    }
  };
  const isNode = (value) => {
    try {
      return typeof apply(nodeType, value, []) === "number";
    } catch {
      return false;
    }
  };

  function keep(value, group) {
    apply(setObject, objects, [++last, { value, group }]);
    return last;
  }

  function known(number) {
    const found = apply(getObject, objects, [number]);
    if (!found) throw new NativeError("Could not find object with given id");
    return found.value;
  }

  /** As Chrome does, with places in brackets, as programs read them. */
  function errorText(error) {
    const name = NativeString(error.name ?? "Error");
    const message = NativeString(error.message ?? "");
    let text = message ? `${name}: ${message}` : name;
    const stack = error.stack;
    if (typeof stack !== "string") return text;
    if (apply(includes, stack, ["\n    at "])) return stack;
    const lines = apply(split, stack, ["\n"]);
    for (let index = 0; index < lines.length; index++) {
      const line = lines[index];
      const at = apply(lastIndexOf, line, ["@"]);
      if (at < 0) continue;
      const place = apply(slice, line, [at + 1]);
      const caller = apply(slice, line, [0, at]);
      text += caller ? `\n    at ${caller} (${place})` : `\n    at ${place}`;
    }
    return text;
  }

  const isError = (value) => {
    try {
      return value instanceof NativeError ||
        typeof value.stack === "string" && typeof value.message === "string";
    } catch {
      return false;
    }
  };

  function nameOf(value) {
    try {
      const name = value.constructor?.name;
      return typeof name === "string" && name ? name : "Object";
    } catch {
      return "Object";
    }
  }

  /** What a program gets to know of an object. */
  function describe(value) {
    if (typeof value === "function") {
      return { type: "function", className: "Function", description: apply(toText, value, []) };
    }
    const className = nameOf(value);
    const answer = { type: "object", className, description: className };
    if (isArray(value)) {
      return { ...answer, subtype: "array", description: `${className}(${value.length})` };
    }
    if (isNode(value)) {
      const name = apply(nodeName, value, []);
      return { ...answer, subtype: "node", description: apply(slice, name, [0]).toLowerCase() };
    }
    if (isError(value)) return { ...answer, subtype: "error", description: errorText(value) };
    if (isView(value)) {
      return { ...answer, subtype: "typedarray", description: `${className}(${value.length ?? value.byteLength})` };
    }
    for (let index = 0; index < brands.length; index++) {
      const { 0: subtype, 1: test } = brands[index];
      if (!passes(test, value)) continue;
      // The prototypes themselves have some of these, too.
      if (subtype === "date" || subtype === "regexp") answer.description = NativeString(value);
      if (subtype === "map" || subtype === "set") answer.description = `${className}(${value.size})`;
      return { ...answer, subtype };
    }
    if (value instanceof NativePromise) return { ...answer, subtype: "promise" };
    return answer;
  }

  /** A copy that has only what fits into JSON. */
  function plain(value, level) {
    if (level > MOST_LEVELS) throw new NativeError("Object reference chain is too long");
    switch (typeof value) {
      case "string":
      case "boolean":
        return value;
      case "number":
        return is(value, -0) ? 0 : value;
      case "undefined":
      case "symbol":
        return undefined;
      case "bigint":
        throw new NativeError("Object couldn't be returned by value");
      case "function":
        return create(null);
    }
    if (value === null) return null;
    if (isArray(value)) {
      const copy = list();
      for (let index = 0; index < value.length; index++) add(copy, plain(value[index], level + 1) ?? null);
      return copy;
    }
    const copy = create(null);
    const keys = keysOf(value);
    for (let index = 0; index < keys.length; index++) {
      const item = plain(value[keys[index]], level + 1);
      if (item !== undefined) {
        defineProperty(copy, keys[index], { value: item, enumerable: true });
      }
    }
    return copy;
  }

  /** Chrome's `RemoteObject`. */
  function shape(value, byValue, group) {
    switch (typeof value) {
      case "undefined":
        return object({ type: "undefined" });
      case "string":
      case "boolean":
        return object({ type: typeof value, value });
      case "number": {
        const text = is(value, -0) ? "-0" : NativeString(value);
        const isPlain = value - value === 0 && !is(value, -0);
        return object(isPlain
          ? { type: "number", value, description: text }
          : { type: "number", unserializableValue: text, description: text });
      }
      case "bigint": {
        const text = `${apply(bigText, value, [])}n`;
        return object({ type: "bigint", unserializableValue: text, description: text });
      }
      case "symbol":
        return object({ type: "symbol", description: apply(symbolText, value, []), objectId: keep(value, group) });
    }
    if (value === null) return object({ type: "object", subtype: "null", value: null });
    if (byValue) {
      return object({ type: typeof value, value: plain(value, 0) });
    }
    return object({ ...describe(value), objectId: keep(value, group) });
  }

  function failure(error, text, group) {
    const exception = shape(error, false, group);
    return object({
      result: exception,
      exceptionDetails: object({
        exceptionId: ++last, text, lineNumber: 0, columnNumber: 0, exception,
      }),
    });
  }

  function argument(given) {
    if (given.objectId !== undefined) return known(given.objectId);
    const special = given.unserializableValue;
    if (special === undefined) return given.value;
    switch (special) {
      case "NaN": return NaN;
      case "Infinity": return Infinity;
      case "-Infinity": return -Infinity;
      case "-0": return -0;
    }
    return BigInt(apply(slice, special, [0, -1]));
  }

  /** The answer, or nothing if it comes later. */
  function finish(value, asked) {
    const { byValue, group } = asked;
    if (asked.waits && value !== null && (typeof value === "object" || typeof value === "function") &&
        typeof value.then === "function") {
      const late = (make) => (value) => {
        let answer;
        try {
          answer = make(value);
        } catch (error) {
          answer = object({ error: NativeString(error?.message ?? error) });
        }
        tell(stringify(object({ id: asked.id, answer })));
      };
      apply(then, resolve(value), [
        late((value) => object({ result: shape(value, byValue, group) })),
        late((error) => failure(error, "Uncaught (in promise)", group)),
      ]);
      return undefined;
    }
    return object({ result: shape(value, byValue, group) });
  }

  function attempt(action, asked) {
    let value;
    try {
      value = action();
    } catch (error) {
      return failure(error, "Uncaught", asked.group);
    }
    return finish(value, asked);
  }

  const actions = {
    __proto__: null,
    evaluate: (asked) => attempt(() => run(asked.source), asked),
    call(asked) {
      const self = asked.self === undefined ? undefined : known(asked.self);
      const values = [];
      for (let index = 0; index < asked.arguments.length; index++) {
        add(values, argument(asked.arguments[index]));
      }
      let called;
      try {
        called = run(`(${asked.source}\n)`);
      } catch (error) {
        return failure(error, "Uncaught", asked.group);
      }
      if (typeof called !== "function") {
        throw new NativeError("Given expression does not evaluate to a function");
      }
      return attempt(() => apply(called, self ?? globalThis, values), asked);
    },
    properties(asked) {
      const from = known(asked.object);
      const result = list();
      const seen = new Set();
      for (let holder = from; holder; holder = asked.own ? null : getPrototypeOf(holder)) {
        const keys = ownKeys(holder);
        for (let index = 0; index < keys.length; index++) {
          const key = keys[index];
          if (seen.has(key)) continue;
          seen.add(key);
          const { value, writable, get, set, configurable, enumerable } =
            getOwnPropertyDescriptor(holder, key) ?? {};
          const property = {
            name: typeof key === "symbol" ? apply(symbolText, key, []) : key,
            configurable: !!configurable,
            enumerable: !!enumerable,
            isOwn: holder === from,
          };
          if (typeof key === "symbol") property.symbol = shape(key, false, asked.group);
          if (get || set) {
            property.get = shape(get, false, asked.group);
            property.set = shape(set, false, asked.group);
          } else {
            property.value = shape(value, false, asked.group);
            property.writable = !!writable;
          }
          add(result, object(property));
        }
      }
      return object({ result });
    },
    release(asked) {
      apply(dropObject, objects, [asked.object]);
      return object({});
    },
    releaseGroup(asked) {
      apply(forEach, objects, [({ group }, number) => {
        if (group === asked.group) apply(dropObject, objects, [number]);
      }]);
      return object({});
    },
    node(asked) {
      const node = known(asked.object);
      if (!isNode(node)) throw new NativeError("Object id doesn't reference a Node");
      return node;
    },
    keep: (asked, node) => object({ result: shape(node, false, asked.group) }),
    bind({ name }) {
      globalThis[name] = (...values) => {
        const payload = values[0];
        if (values.length !== 1 || typeof payload !== "string") {
          throw new NativeError("Invalid arguments: should be exactly one string.");
        }
        tell(stringify(object({ binding: name, payload })));
      };
      return object({});
    },
  };

  return {
    start(runs, tells) {
      run = runs;
      tell = tells;
    },
    ask(text, node) {
      const asked = parse(text);
      let answer;
      try {
        answer = actions[asked.action](asked, node);
      } catch (error) {
        return stringify(object({ error: NativeString(error?.message ?? error) }));
      }
      if (asked.action === "node") return answer;
      return answer === undefined ? "" : stringify(answer);
    },
  };
}

/** Of worlds that a program has asked for. The page's own is the empty text. `inspector_agent.rs`
 * knows it too. */
const PREFIX = "protocol:";
const makesAgent = `(${makeAgent})()`;
const agent = globalThis.__sanderlingAgent;

/** Those that a program knows. The number of one is that of the document's token and the place. */
let worlds = [];
/** Who waits for an agent. */
let late = new Map();
let lastLate = 0;
let isPrepared = false;

const contextOf = (place) => token * 1000 + place + 1;
const worldOf = (context) => {
  const world = Math.floor(context / 1000) === token ? worlds[(context % 1000) - 1] : undefined;
  if (!world) throw new Error("Cannot find context with specified id");
  return world;
};

function worldNamed(name) {
  const inner = name === undefined ? "" : PREFIX + name;
  let place = worlds.findIndex((world) => world.inner === inner);
  if (place >= 0) return worlds[place];
  place = worlds.length;
  const world = { name: name ?? "", inner, id: contextOf(place) };
  worlds.push(world);
  const isDefault = name === undefined;
  // This makes the world too.
  ask(world, { action: "releaseGroup" });
  emit("Runtime.executionContextCreated", {
    context: {
      id: world.id,
      origin: location.origin,
      name: world.name,
      uniqueId: String(world.id),
      auxData: { isDefault, type: isDefault ? "default" : "isolated", frameId: frameOf?.() },
    },
  });
  return world;
}

const numbered = (world, shape) => {
  if (shape?.objectId !== undefined) shape.objectId = `${world.id}.${shape.objectId}`;
};

/** An agent does not know the numbers of the worlds. */
function complete(world, answer) {
  if (answer.error !== undefined) throw new Error(answer.error);
  numbered(world, answer.result);
  numbered(world, answer.exceptionDetails?.exception);
  if (answer.exceptionDetails) answer.exceptionDetails.executionContextId = world.id;
  if (Array.isArray(answer.result)) {
    for (const property of answer.result) {
      for (const name of ["value", "get", "set", "symbol"]) numbered(world, property[name]);
    }
  }
  return answer;
}

function ask(world, message, node) {
  const answer = agent(world.inner, JSON.stringify(message), node, makesAgent);
  if (answer === undefined) throw new Error("Cannot run scripts there");
  if (typeof answer !== "string") return answer;
  if (answer) return complete(world, JSON.parse(answer));
  return new Promise((resolve, reject) => late.set(message.id, { world, resolve, reject }));
}

/** The engine calls this for what an agent has to say. The page may have a hand in it. */
globalThis.inspectorReport = (inner, text) => {
  const { id, answer, binding, payload } = JSON.parse(text);
  if (typeof binding === "string") {
    const world = worlds.find((world) => world.inner === inner);
    if (world && typeof payload === "string") {
      emit("Runtime.bindingCalled", { name: binding, payload, executionContextId: world.id });
    }
    return;
  }
  const waiting = late.get(id);
  if (waiting?.world.inner !== inner) return;
  late.delete(id);
  try {
    waiting.resolve(complete(waiting.world, answer));
  } catch (error) {
    waiting.reject(error);
  }
};

function objectIn(text) {
  const [context, number] = String(text).split(".").map(Number);
  return { world: worldOf(context), number };
}

nodeOfObject = (text) => {
  const { world, number } = objectIn(text);
  const node = ask(world, { action: "node", object: number });
  if (!(node instanceof Node)) throw new Error("Could not find node with given id");
  return node;
};

const wishes = (params) => ({
  id: ++lastLate,
  waits: !!params.awaitPromise,
  byValue: !!params.returnByValue,
  group: params.objectGroup,
});

methods["Runtime.evaluate"] = (params) => {
  const world = params.contextId === undefined ? worldNamed() : worldOf(params.contextId);
  return ask(world, { ...wishes(params), action: "evaluate", source: params.expression });
};

methods["Runtime.callFunctionOn"] = (params) => {
  const self = params.objectId === undefined ? undefined : objectIn(params.objectId);
  const world = self?.world ??
    (params.executionContextId === undefined ? worldNamed() : worldOf(params.executionContextId));
  const given = (params.arguments ?? []).map((argument) => {
    if (argument.objectId === undefined) return argument;
    const { world: other, number } = objectIn(argument.objectId);
    if (other !== world) {
      throw new Error("Argument should belong to the same JavaScript world as target object");
    }
    return { objectId: number };
  });
  return ask(world, {
    ...wishes(params), action: "call", source: params.functionDeclaration, self: self?.number, arguments: given,
  });
};

methods["Runtime.getProperties"] = (params) => {
  const { world, number } = objectIn(params.objectId);
  return ask(world, { action: "properties", object: number, own: !!params.ownProperties, group: params.objectGroup });
};
methods["Runtime.releaseObject"] = (params) => {
  const { world, number } = objectIn(params.objectId);
  return ask(world, { action: "release", object: number });
};
methods["Runtime.releaseObjectGroup"] = ({ objectGroup: group }) => {
  for (const world of worlds) ask(world, { action: "releaseGroup", group });
};

methods["DOM.resolveNode"] = (params) => {
  const node = nodeOf(params);
  const world = params.executionContextId === undefined ? worldNamed() : worldOf(params.executionContextId);
  return { object: ask(world, { action: "keep", group: params.objectGroup }, node).result };
};
methods["DOM.requestNode"] = (params) => ({ nodeId: idOf(nodeOf(params)) });

methods["Page.createIsolatedWorld"] = ({ worldName = "" }) => ({
  executionContextId: worldNamed(worldName).id,
});

const bound = [];
function bind(world, name) {
  const key = `${world.inner} ${name}`;
  if (bound.includes(key)) return;
  bound.push(key);
  ask(world, { action: "bind", name });
}

const runQuietly = (world, source) => ask(world, { action: "evaluate", source, group: "start" });

/** A binding for every world, or for one that has a name. */
methods["Runtime.addBinding"] = ({ name, executionContextName, executionContextId }) => {
  if (executionContextId !== undefined) return bind(worldOf(executionContextId), name);
  if (executionContextName) return bind(worldNamed(executionContextName), name);
  for (const world of worlds) bind(world, name);
};

/** Ours: a script for new documents that should run in this one at once. */
methods["Page.runScript"] = ({ worldName, source }) =>
  void runQuietly(worldNamed(worldName || undefined), source);

// How far the page is

const lifecycle = (name) => emit("Page.lifecycleEvent", { name });
function followLoading() {
  document.addEventListener("DOMContentLoaded", () => lifecycle("DOMContentLoaded"), { once: true });
  addEventListener("load", (event) => {
    if (event.target === document) lifecycle("load");
  }, { once: true });
}

/** `document.open()` takes all listeners away. The engine calls this then. */
globalThis.inspectorReopened = () => {
  if (isPrepared) followLoading();
};

let address;
function tellAddress() {
  if (location.href === address) return;
  address = location.href;
  emit("Page.navigatedWithinDocument", { frameId: frameOf?.(), url: address, navigationType: "historyApi" });
}
/** Ours: looks whether the page has changed its own address, as `history.pushState` does. */
methods["Page.checkAddress"] = tellAddress;

/** Ours: the last file field that was clicked, once. Whoever wants to choose files asks for it. */
let fileField;
methods["DOM.takeClickedFileField"] = () => {
  const field = fileField;
  fileField = undefined;
  return field ? { backendNodeId: idOf(field), isMultiple: field.multiple } : {};
};

/** Ours, for a frame. */
methods["Page.goTo"] = ({ url }) => {
  location.href = url;
};
methods["Page.setDocumentContent"] = ({ html }) => {
  document.open();
  document.write(html);
  document.close();
};

const nextFrame = () => new Promise((resolve) => requestAnimationFrame(resolve));
/** Ours: waits until the page has its new size, too. */
methods["Page.scrollTo"] = async ({ x, y }) => {
  await nextFrame();
  scrollTo({ left: x, top: y, behavior: "instant" });
  await nextFrame();
};

methods["Page.getLayoutMetrics"] = () => {
  const root = document.documentElement;
  const view = { pageX: scrollX, pageY: scrollY, clientWidth: root?.clientWidth || innerWidth, clientHeight: root?.clientHeight || innerHeight };
  const page = document.scrollingElement ?? root;
  const content = { x: 0, y: 0, width: page?.scrollWidth ?? innerWidth, height: page?.scrollHeight ?? innerHeight };
  const larger = (box) => Object.fromEntries(
    Object.entries(box).map(([name, length]) => [name, length * devicePixelRatio]));
  const visual = { offsetX: 0, offsetY: 0, ...view, clientWidth: innerWidth, clientHeight: innerHeight, scale: 1, zoom: 1 };
  return {
    layoutViewport: larger(view),
    visualViewport: { ...visual, clientWidth: innerWidth * devicePixelRatio, clientHeight: innerHeight * devicePixelRatio },
    contentSize: larger(content),
    cssLayoutViewport: view,
    cssVisualViewport: visual,
    cssContentSize: content,
  };
};

// Where things are

function frameElement(name) {
  for (const element of document.querySelectorAll("iframe")) if (frameOf(element) === name) return element;
  for (const node of everything(document)) {
    if (node instanceof HTMLIFrameElement && frameOf(node) === name) return node;
  }
  throw new Error("Frame with the given id was not found.");
}
/** Ours: the element of a frame in this document. */
methods["DOM.getOwnerOf"] = ({ child }) => {
  const id = idOf(frameElement(child));
  return { nodeId: id, backendNodeId: id };
};
/** Ours: where the inside of a frame begins. */
methods["DOM.getPlaceOf"] = ({ child }) => {
  const element = frameElement(child);
  const { left, top } = element.getBoundingClientRect();
  const style = getComputedStyle(element);
  return {
    x: left + element.clientLeft + parseFloat(style.paddingLeft),
    y: top + element.clientTop + parseFloat(style.paddingTop),
  };
};
methods["DOM.getContentQuads"] = (params) => {
  let node = nodeOf(params);
  if (node.nodeType !== Node.ELEMENT_NODE) {
    const range = node.ownerDocument.createRange();
    range.selectNodeContents(node);
    node = range;
  }
  const boxes = Array.from(node.getClientRects());
  if (!boxes.length) throw new Error("Could not compute content quads.");
  return { quads: boxes.map(({ left, top, right, bottom }) => quad(left, top, right, bottom)) };
};

/** The browser puts a call of this into every new document, before the page's own scripts, and
 * asks for it as a method too, for documents that were there already. */
inspector.prepare = ({ scripts, bindings }) => {
  if (isPrepared) return;
  isPrepared = true;
  address = location.href;
  lifecycle("init");
  if (document.readyState === "loading") {
    followLoading();
  } else {
    lifecycle("DOMContentLoaded");
    if (document.readyState === "complete") lifecycle("load");
    else followLoading();
  }
  addEventListener("popstate", tellAddress);
  addEventListener("hashchange", tellAddress);
  addEventListener("click", (event) => {
    const target = event.composedPath()[0];
    if (target instanceof HTMLInputElement && target.type === "file") fileField = target;
  }, true);
  worldNamed();
  for (const { world } of scripts) if (world) worldNamed(world);
  for (const { name, world } of bindings) {
    if (world) bind(worldNamed(world), name);
    else for (const each of worlds) bind(each, name);
  }
  for (const { world, source } of scripts) if (source) runQuietly(worldNamed(world || undefined), source);
};
methods["Runtime.prepare"] = (config) => inspector.prepare(config);

/** For programs: files for a file field. */
methods["DOM.setFiles"] = ({ files, ...params }) => {
  const field = nodeOf(params);
  if (!(field instanceof HTMLInputElement) || field.type !== "file") {
    throw new Error("Node is not a file input element");
  }
  const transfer = new DataTransfer();
  for (const { name, type, modified, data } of files) {
    const bytes = Uint8Array.from(atob(data), (letter) => letter.charCodeAt(0));
    transfer.items.add(new File([bytes], name, { type, lastModified: modified }));
  }
  field.files = transfer.files;
  field.dispatchEvent(new Event("input", { bubbles: true, composed: true }));
  field.dispatchEvent(new Event("change", { bubbles: true }));
};

inspector.forgetWorlds = () => {
  worlds = [];
  late = new Map();
  bound.length = 0;
  isPrepared = false;
  fileField = undefined;
};
