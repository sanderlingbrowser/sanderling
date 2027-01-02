(() => {
  function assert(ok, name) { if (!ok) throw Error(name); }
  const keys = ["a", "b", "c", "d", "e"];
  const row = {a: true, b: true, c: true, d: true, e: true};
  const valid = key => typeof row[key] === "boolean";
  for (let i = 0; i < 3500; i++) assert(keys.every(valid), "hot callback");

  const explicit = { test(value, index, array) { return array === keys && array[index] === value; } };
  const rest = { test(value, ...later) { return later.length === 2 && later[1][later[0]] === value; } };
  const reflected = { test(v) { return arguments.length === 3 && arguments[2][arguments[1]] === v; } };
  const dynamic = { test(v) { return eval("arguments.length === 3 && arguments[2][arguments[1]] === v"); } };
  const receiver = {};
  function sloppy(v) { return this === receiver && sloppy.arguments.length === 3 && arguments[2][arguments[1]] === v; }
  function strict(v) { "use strict"; return this === undefined && arguments.length === 3 && typeof v === "string"; }
  function outer(a) { return keys.every(() => arguments.length === 1 && arguments[0] === a); }
  const bound = function(v, i, array) { return this === receiver && array === keys && array[i] === v; }.bind(receiver);
  const applied = [];
  const proxy = new Proxy(valid, {apply(f, self, args) {
    applied.push(args.length);
    return args.length === 3 && args[2] === keys && args[2][args[1]] === args[0] && Reflect.apply(f, self, args);
  }});
  for (let i = 0; i < 1000; i++) {
    assert(keys.every(explicit.test) && keys.every(rest.test), "parameter arity");
    assert(keys.every(reflected.test) && keys.every(dynamic.test), "arguments and direct eval");
    assert(keys.every(sloppy, receiver) && keys.every(strict), "strict or sloppy call");
    assert(keys.every(bound) && outer("lexical"), "bound and lexical args");
  }
  assert(keys.every(proxy) && applied.join() === "3,3,3,3,3", "proxy arguments");

  let order = "";
  const a = [1, 2, , 4];
  const proto = Object.create(Array.prototype);
  Object.defineProperty(proto, "2", {get() { order += "g"; return 3; }});
  Object.setPrototypeOf(a, proto);
  const keep = v => {
    order += v;
    if (v === 1) { delete a[1]; a.push(5); assert(keys.every(valid), "reentry"); }
    return v !== 3;
  };
  assert(!a.every(keep) && order === "1g3", "holes, prototype, mutation, early return");
  let seen = [];
  assert([, undefined, "a"].every(x => { seen.push(x); return true; }) && seen.length === 2 && seen[0] === undefined, "undefined or absent");
  const marker = {};
  const failed = [1,2];
  Object.defineProperty(failed, "1", {get() { throw marker; }});
  try { failed.every(() => true); throw Error("missing getter throw"); } catch(e) { assert(e === marker, "getter exception"); }
  try { keys.every(() => { throw marker; }); throw Error("missing callback throw"); } catch(e) { assert(e === marker, "callback exception"); }

  const frame = document.createElement("iframe");
  document.body.append(frame);
  try {
    const callback = frame.contentWindow.Function("v", "return arguments.length === 3 && arguments[2][arguments[1]] === v");
    assert(keys.every(callback), "cross-realm arguments");
    const throws = frame.contentWindow.Function("v", "throw new TypeError(v)");
    try { keys.every(throws); throw Error("missing foreign throw"); }
    catch (e) { assert(e instanceof frame.contentWindow.TypeError, "foreign exception"); }
  } finally { frame.remove(); }
  assert(keys.every(valid), "after changed callbacks");
  return "every callbacks ok";
})()
