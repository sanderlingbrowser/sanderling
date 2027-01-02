(() => {
  function read(value) { return value.length; }
  function check(value) { if (!value) throw new Error("wrong length"); }
  const items = [], ordinary = {length: -1};
  let gets = 0;
  const inherited = Object.create({get length() { ++gets; return this.size; }});
  inherited.size = 31;
  const proxy = new Proxy(items, { get(o, k, receiver) {
    if (k === "length") { ++gets; return 73; }
    return Reflect.get(o, k, receiver);
  }});
  for (let round = 0; round < 64; ++round) {
    for (let i = 0; i < 32; ++i) {
      items.push(i);
      check(read(items) === i + 1);
    }
    check(read(ordinary) === -1 && read("A\u{1F600}") === 3);
    check(read(inherited) === 31 && read(proxy) === 73);
    items.length = 0;
    check(read(items) === 0 && gets === 2 * (round + 1));
  }
  items[100000] = true;
  check(read(items) === 100001);
  items.length = 5;
  check(read(items) === 5);
  const revocable = Proxy.revocable(items, {});
  check(read(revocable.proxy) === 5);
  revocable.revoke();
  let threw = false;
  try { read(revocable.proxy); } catch (error) { threw = error instanceof TypeError; }
  check(threw && read(function (x, y) {}) === 2 && read(new Uint8Array(7)) === 7);
  return "array lengths ok";
})()
