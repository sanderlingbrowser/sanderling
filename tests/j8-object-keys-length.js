(() => {
  const keys = Object.keys;
  function equal(actual, expected) {
    if (actual !== expected) throw Error("expected " + String(expected) + ", got " + String(actual));
  }
  function count(object) { return Object.keys(object).length; }
  function nested(row) { return Object.keys(row.value).length; }
  const row = {a: 1, b: 2}, wrapper = {value: row};
  let total = 0;
  for (let i = 0; i < 12000; ++i) total += count(row) + nested(wrapper);
  equal(total, 48000);

  let reads = 0;
  Object.defineProperty(row, "visible", {enumerable: true, get() { ++reads; throw Error("called getter"); }});
  Object.defineProperty(row, "b", {enumerable: false});
  row[Symbol("ignored")] = true;
  equal(count(row), 2);
  equal(reads, 0);
  delete row.a;
  row[5] = "five";
  row[1] = "one";
  row["01"] = "padded";
  equal(count(row), 4);
  equal(keys(row).join("|"), "1|5|visible|01");
  const escaped = keys(row);
  escaped.length = 0;
  equal(count(row), 4);
  equal(keys(row).length, 4);
  equal(count([, , 7]), 1);
  equal(count("abc"), 3);

  let order = "";
  const token = {};
  const proxy = new Proxy({a: 0}, {
    ownKeys() { order += "k"; return ["a"]; },
    getOwnPropertyDescriptor(t, key) { order += key; return Reflect.getOwnPropertyDescriptor(t, key); },
  });
  equal(count(proxy), 1);
  equal(order, "ka");
  try { count(new Proxy({}, {ownKeys() { throw token; }})); throw Error("missing throw"); }
  catch (error) { equal(error, token); }

  function guarded(holder, value) {
    try { return holder.keys(value).length; } catch (error) { return error; }
  }
  for (let i = 0; i < 1200; ++i) equal(guarded(Object, row), 4);
  equal(guarded({keys() { throw token; }}, row), token);
  equal(guarded({keys() { return {get length() { throw token; }}; }}, row), token);
  equal(guarded(Object, row), 4);

  const saved = Object.getOwnPropertyDescriptor(Object, "keys");
  try {
    Object.defineProperty(Object, "keys", {configurable: true, get() {
      order += "g";
      return function(argument) {
        equal(this, Object);
        equal(argument, row);
        order += "f";
        return {get length() { order += "l"; return token; }};
      };
    }});
    equal(count(row), token);
    equal(order, "kagfl");
  } finally { Object.defineProperty(Object, "keys", saved); }
  equal(count(row), 4);

  const frame = document.createElement("iframe");
  document.body.append(frame);
  try {
    const foreign = frame.contentWindow;
    function method(holder, x) { return holder.keys(x).length; }
    for (let i = 0; i < 128; ++i) equal(method(foreign.Object, row), 4);
    try { method(foreign.Object, null); throw Error("missing foreign error"); }
    catch (error) { equal(error instanceof foreign.TypeError, true); }
  } finally { frame.remove(); }
  return "keys length ok";
})()
