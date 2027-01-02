(() => {
  function check(ok, label) { if (!ok) throw Error(label); }
  const keys = ["a", "b", "c", "d", "e"];
  const first = {a: true, b: false, c: true, d: false, e: true};
  const other = {a: true, b: false, c: "changed", d: true, e: false};
  function checks(row) { return key => typeof row[key] === "boolean"; }
  for (let i = 0; i < 8000; i++) {
    const good = i % 5 !== 0;
    check(keys.every(checks(good ? first : other)) === good, "fresh capturing closure");
  }
  const marker = {};
  const last = {get value() { throw marker; }};
  const target = {check(value, index, all) { return all === keys && all[index] === value; }};
  const wrapped = new Proxy(target.check, {apply(f, self, args) {
    check(args.length === 3 && self === undefined, "proxy receiver and arguments");
    return Reflect.apply(f,self,args);
  }});
  check(keys.every(wrapped), "replacement callback");
  try { keys.every(() => last.value); throw Error("lost failure"); } catch (e) { check(e === marker, "callback throw"); }
  const order = [];
  const nested = {get a() { order.push("a"); check(keys.every(checks(first)), "reentrant every"); return true; }, b: "stop"};
  check(!keys.every(checks(nested)) && order.join() === "a", "getter and early exit");
  let calls = 0;
  const sparse = [1, , 3, 4];
  const proto = Object.create(Array.prototype);
  Object.defineProperty(proto, "1", {get() { calls++; delete sparse[2]; return 2; }});
  Object.setPrototypeOf(sparse,proto);
  let sequence = "";
  check(sparse.every(x => (sequence += x, true)) && calls === 1 && sequence === "124", "changed indexed prototype");
  for (let i = 0; i < 2; i++) {
    const frame = document.createElement("iframe");
    document.body.append(frame);
    try {
      const realm = frame.contentWindow;
      const foreign = realm.Function("xs", "return xs.every((v, i, all) => v === all[i])");
      const foreignThrow = realm.Function("v", "throw new RangeError(v)");
      check(foreign(keys), "separate realm");
      try { keys.every(foreignThrow); throw Error("lost foreign failure"); }
      catch (e) { check(e instanceof realm.RangeError, "foreign exception"); }
    } finally { frame.remove(); }
    check(keys.every(checks(first)), "after realm removal");
  }
  return "twin callbacks ok";
})()
