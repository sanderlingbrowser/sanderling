(() => {
  const items = [3, 4, 5];
  let active, log, expectedReceiver = items;
  function snapshot() {
    let args, caller;
    try {
      const v = active.arguments;
      args = v === null ? "null" : [v.length, v[2] === expectedReceiver].join("/");
    } catch(e) { args = "throws " + e.name; }
    try {
      const f = active.caller;
      caller = f === null ? "null" : typeof f;
    } catch(e) { caller = "throws " + e.name; }
    const key = args + ", " + caller;
    log[key] = (log[key] || 0) + 1;
  }
  const observer = {get ok() { snapshot(); return true; }};
  const method = Function("observer", "return ({ inspect(value) { return observer.ok; } }).inspect")(observer);
  const arrow = Function("observer", "return value => observer.ok")(observer);
  const ordinary = Function("observer", "return function watch(value) { return arguments.length === 3 && observer.ok; }")(observer);
  const strict = Function("observer", "return function watch(value) { 'use strict'; return observer.ok; }")(observer);
  const checks = {};
  for (const [name, callback] of [["method",method],["arrow",arrow],["strict",strict],["ordinary",ordinary]]) {
    active = callback;
    const record = (phase, n, run) => {
      log = {};
      for (let i = 0; i < n; i++) if (!run()) throw Error(phase);
      checks[name + "-" + phase] = log;
    };
    record("direct", 1, () => callback(3, 0, items));
    record("cold", 1, () => items.every(callback));
    record("training", 1600, () => items.every(callback));
    record("warm", 16, () => items.every(callback));
  }
  return JSON.stringify(checks);
})()
