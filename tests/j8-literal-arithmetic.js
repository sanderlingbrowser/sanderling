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
  return "literal arithmetic ok";
})()
