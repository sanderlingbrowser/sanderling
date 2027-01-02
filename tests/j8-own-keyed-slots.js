(() => {
  function check(result) { if (!result) throw Error("wrong computed property"); }
  function read(o, key) { return o[key]; }
  function write(o, key, v) { "use strict"; o[key] = v; }
  const left = {a: 4, b: 9}, right = {a: 1, b: 7};
  for (let i = 0; i < 12000; ++i) {
    const key = i & 1 ? "a" : "b";
    write(left, key, i);
    check(read(left, key) === i && read(right, key) === (i & 1 ? 1 : 7));
  }
  let gotten = 0, set = 0;
  Object.defineProperty(left, "a", {
    configurable: true, get() { return ++gotten; }, set(v) { set += v; }
  });
  write(left, "a", 3);
  check(read(left, "a") === 1 && set === 3);
  delete left.a;
  Object.setPrototypeOf(left, {get a() { return this.b + 1; }});
  check(read(left, "a") === left.b + 1);
  Object.defineProperty(left, "b", {writable: false});
  let threw = false;
  try { write(left, "b", 0); } catch (error) { threw = error instanceof TypeError; }
  check(threw && read(left, "b") === 11998);
  let calls = 0;
  const proxy = new Proxy(right, {
    get(o, k) { ++calls; return Reflect.get(o, k); },
    set(o, k, v) { ++calls; return Reflect.set(o, k, v); }
  });
  write(proxy, "a", 42);
  check(read(proxy, "a") === 42 && calls === 2);
  const array = [3];
  write(array, "0", 5);
  write(right, "0.1", 12);
  check(read(right, "0.1") === 12);
  const sym = Symbol("a");
  write(right, sym, 11);
  const o = {get key() { ++calls; return "b"; }};
  const key = { toString() { return o.key; } };
  check(read(array, "0") === 5 && read(right, sym) === 11 && read(right, key) === 7 && calls === 3);
  return "keyed slots ok";
})()
