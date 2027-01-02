(() => {
  const check = (condition) => { if (!condition) throw new Error("wrong JSON record"); };
  for (const count of [1, 7, 16, 17]) {
    const keys = Array.from({length: count}, (_, i) => "k" + i);
    const record = Object.fromEntries(keys.map((key, i) => [key, i]));
    const text = JSON.stringify(record);
    const [first, second] = JSON.parse("[" + text + "," + text + "]");
    first.k0 = 99;
    check(JSON.stringify(second) === text && JSON.stringify(JSON.parse(text)) === text);
    record.k0 = JSON.parse(text);
    const nested = JSON.stringify(record);
    check(JSON.stringify(JSON.parse(nested)) === nested);
    const last = keys[keys.length - 1];
    const changed = JSON.parse(text.slice(0, -1) + ',"' + last + '":87,"extra":42}');
    check(changed[last] === 87 && changed.extra === 42);
    check(JSON.stringify(JSON.parse('{"k0":1}')) === '{"k0":1}');
  }
  const wide = {};
  for (let i = 0; i < 80; ++i) wide["k" + i] = i;
  const mixed = JSON.parse("[" + JSON.stringify(wide) + ',{"k0":[{"k0":1}],"tail":2}]');
  check(mixed[0].k79 === 79 && mixed[1].k0[0].k0 === 1 && mixed[1].tail === 2);
  const spaced = '{ "" : 1, "έ" : 2, "abc" : 3 }';
  const names = JSON.parse("[" + spaced + "," + spaced + ',{"":4,"έ":5,"abd":6}]');
  check(names[1][""] === 1 && names[1]["έ"] === 2 && names[1].abc === 3 && names[2].abd === 6);
  let missingColon = false;
  try { JSON.parse("[" + spaced + ',{"":1,"έ" 2}]'); } catch (error) { missingColon = error instanceof SyntaxError; }
  check(missingColon);
  const escaped = '{"a\\\\n":1,"b\\\"c":2,"line\\nbreak":3}';
  check(JSON.stringify(JSON.parse(escaped)) === escaped);
  for (const invalid of ['{"line\nbreak":1}', '{"a\\q":1}', '{"k0":1,}', '{"k0":}']) {
    let caught = false;
    try { JSON.parse(invalid); } catch (error) { caught = error instanceof SyntaxError; }
    check(caught);
  }
  const revived = JSON.parse('{"k0":-0,"k1":7}', (key, value, context) => {
    if (key === "k0") {
      check(context.source === "-0" && Object.is(value, -0));
      return JSON.parse('{"k0":42}').k0;
    }
    return value;
  });
  check(revived.k0 === 42 && revived.k1 === 7);
  return "record shapes ok";
})()
