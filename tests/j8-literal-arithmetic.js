(() => {
  function same(actual, expected) {
    if (!Object.is(actual, expected)) throw Error("expected " + expected + ", got " + actual);
  }

  // Compare literal and parameter operands inside the same function during warm-up and execution.
  function compare(x, y, negative, zero, huge) {
    same(17 % 4, x % y);
    same(-16 % 4, negative % y);
    same(17.5 % 4, (x + 0.5) % y);
    same(-0 * 4, -zero * y);
    same(0 / -4, zero / -y);
    same(0 / 0, zero / zero);
    same(17 / -0, x / -zero);
    same(-0 + -0, -zero + -zero);
    same(0 - -0, zero - -zero);
    same(1e309 % 4, huge % y);
    same(17 % 1e309, x % huge);
    same(1e309 - 1e309, huge - huge);
    same(17 / 4, x / y);
    same(+17 + (+4), +x + (+y));
    same(1e308 * 4, (1e308 * (x - 16)) * y);
    same(5e-324 / 4, (5e-324 * (x - 16)) / y);
  }
  for (let i = 0; i < 12000; ++i) compare(17, 4, -16, 0, Infinity);

  let order = "";
  function operand(tag, value) {
    order += tag;
    return {valueOf() { order += tag.toLowerCase(); return value; }};
  }
  same(operand("L", 17) % operand("R", 4), 1);
  same(order, "LRlr");
  same("17" + 4, "174");
  same(17n % 4n, 1n);
  try { void (17n % 4); throw Error("missing mixed-type exception"); }
  catch (e) { if (!(e instanceof TypeError)) throw e; }
  const marker = {};
  try { void (1 / {valueOf() { throw marker; }}); throw Error("missing conversion"); }
  catch (e) { same(e, marker); }
  same(false && (17 % operand("X", 4)), false);
  same(order, "LRlr");

  function and(x, emit) { return x > 17 % 4 && emit(); }
  function or(x, emit) { return x <= 17 % 4 || emit(); }
  const payload = {};
  let calls = 0;
  const emit = () => { ++calls; return payload; };
  for (let i = 0; i < 2200; ++i) {
    same(and(0, emit), false);
    same(or(1, emit), true);
    same(and(2n, emit), payload);
    same(or(NaN, emit), payload);
  }
  same(calls, 4400);
  const box = { get x() { order += "P"; return {valueOf() { order += "p"; return 2; }}; } };
  same(box.x > 1 && (order += "R", payload), payload);
  same(order, "LRlrPpR");
  try { and({valueOf() { throw marker; }}, emit); throw Error("missing comparison throw"); }
  catch (e) { same(e, marker); }
  try { or(Symbol(), emit); throw Error("missing Symbol error"); }
  catch (e) { if (!(e instanceof TypeError)) throw e; }
  same(calls, 4400);
  same((null === 1 + 0) ?? payload, false);
  same((0 !== -2 + 2) && payload, false);
  same((5 > 32767 + 1) && payload, false);
  same("x" + (1 + 2), "x3");
  let minusZero = 0;
  minusZero += -0 * 4;
  same(minusZero, 0);
  same(1 / (0 / -4), -Infinity);

  function accumulate(read, rows) {
    let sum = 2;
    for (let i = 0; i < rows.length; ++i) sum += read(rows[i]);
    return sum;
  }
  let visits = 0;
  const rows = [3, {valueOf() { ++visits; return 5; }}];
  function identity(x) { return x; }
  for (let i = 0; i < 1800; ++i) same(accumulate(identity, rows), 10);
  same(visits, 1800);
  same(accumulate(identity, ["x", 5]), "2x5");
  function guards() {
    let a = 3, b = 4, c = 5, d = 6;
    a += identity(a = 10);
    b *= identity((b = 7, 2));
    c += eval("c = 40; 3");
    const getter = { get x() { d = 20; return 5; } };
    d += identity(getter.x);
    return [a, b, c, d].join();
  }
  same(guards(), "13,8,8,11");
  function assignedInArgument() {
    let a = 3, b = 4, c = 5;
    a += identity(a = 10);
    b *= identity([7, 2][b = 1]);
    c -= identity(...[c = 2]);
    return [a, b, c].join();
  }
  same(assignedInArgument(), "13,8,3");
  function parameter(p) {
    const args = arguments;
    function update() { args[0] = 9; return 4; }
    p += update();
    return p;
  }
  same(parameter(3), 7);
  function caught(read) {
    let total = 17;
    try { total += read(); } catch (error) { if (error !== marker) throw error; }
    return total;
  }
  same(caught(() => { throw marker; }), 17);
  same(caught(() => ({valueOf() { throw marker; }})), 17);
  return "literal arithmetic ok";
})()
