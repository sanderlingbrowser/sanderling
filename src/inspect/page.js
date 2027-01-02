// The part of the inspector that is in each document: takes calls from the browser and answers them.
// The files after this one add their methods to `methods`. All of them share one function, so what
// is declared here is known there.

// A page that comes into the same window as an empty one before it has the same world.
if (globalThis.inspector) {
  globalThis.inspector.start();
  return;
}

const host = globalThis.__sanderlingHost;
/** See `dom/inspecting.rs` in the engine's script crate. */
const engine = globalThis.__sanderlingInspect;
/** Programs may talk to several browsers at once, so the names of frames can have a start of their own. */
const nameOfFrame = (id) => (FRAMES && id ? `${FRAMES}-${id.match(/\d+/g).join("-")}` : id);
const frameOf = (frame) => nameOfFrame(globalThis.__sanderlingFrame?.(frame));

/** Answers calls: `methods["DOM.getDocument"] = (params) => result`. May be async. */
const methods = Object.create(null);

/** Called when the inspector starts in a new document of this world. */
const starters = [];

let nextId = 0;
let ids = new WeakMap();
/** Those that the browser knows. A world makes a new object for a node when nothing holds the last
 * one, so these have to be held. Nodes that leave the page are let go of in `dom.js`. */
let nodes = new Map();

/** The number of a node, for the browser. Each is given out only once. */
function idOf(node) {
  let id = ids.get(node);
  if (id === undefined) {
    id = nextId++;
    ids.set(node, id);
    nodes.set(id, node);
  }
  return id;
}

/** Set in `runtime.js`. */
let nodeOfObject;

function nodeOf(params) {
  if (params.objectId !== undefined) return nodeOfObject(params.objectId);
  const node = nodes.get(params.nodeId ?? params.backendNodeId);
  if (!node) throw new Error("Could not find node with given id");
  return node;
}

/** Tells the browser of something that nobody has asked for just now. */
function emit(event, params) {
  host(JSON.stringify({ event, params, isLate: true })).catch(() => {});
}

async function answer(call) {
  let reply;
  try {
    const method = methods[call.method];
    if (!method) throw new Error(`'${call.method}' wasn't found`);
    reply = { id: call.id, value: (await method(call.params ?? {})) ?? {} };
  } catch (error) {
    reply = { id: call.id, error: String(error?.message ?? error) };
  }
  host(JSON.stringify({ ...reply, isLate: true })).catch(() => {});
}

let running;
/** Chance decides on it, so no two documents have the same. */
let token;

async function run(page) {
  token = 1 + Math.floor(Math.random() * 2 ** 40);
  inspector.forgetWorlds();
  const frame = { frameId: frameOf(), parentId: nameOfFrame(engine("parent")), name: window.name, token };
  let message = { isFirst: true, params: frame };
  for (;;) {
    let text;
    try {
      text = await host(JSON.stringify(message));
    } catch {
      // Nobody watches any more. Somebody may again later.
      if (running === page) running = undefined;
      for (const stop of stoppers) stop();
      ids = new WeakMap();
      nodes = new Map();
      return;
    }
    if (document !== page) return;
    message = {};
    const call = JSON.parse(text);
    if (call.firstId !== undefined) {
      nextId = call.firstId + 1;
      ids = new WeakMap();
      nodes = new Map();
      for (const start of starters) start();
    } else {
      answer(call);
    }
  }
}

/** Called when nobody watches any more. */
const stoppers = [];

const inspector = {
  start() {
    if (running === document) return;
    running = document;
    run(document);
  },
};
globalThis.inspector = inspector;
