(() => {
  function same(actual, expected) {
    if (JSON.stringify(actual) !== JSON.stringify(expected)) {
      throw new Error(JSON.stringify({ actual, expected }));
    }
  }
  const pattern = /(\d+)(-(alpha|beta))?/g;
  const input = "A12-beta;7!";
  for (const [end, match, digits, suffix, channel, before, after] of [
    [8, "12-beta", "12", "-beta", "beta", "A", ";7!"],
    [10, "7", "7", "", "", "A12-beta;", "!"],
  ]) {
    same(pattern.test(input), true);
    same([pattern.lastIndex, RegExp.lastMatch, RegExp.$1, RegExp.$2, RegExp.$3,
      RegExp.leftContext, RegExp.rightContext], [end, match, digits, suffix, channel, before, after]);
  }
  same(pattern.test(input), false);
  same([pattern.lastIndex, RegExp.lastMatch, RegExp.$1], [0, "7", "7"]);
  same(Array.from(pattern.exec(input)), ["12-beta", "12", "-beta", "beta"]);
  for (const [re, subject, result, group] of [
    [/(a|ab)c/, "abc", true, "ab"],
    [/^(a+)\1$/, "aaaa", true, "aa"],
    [/(?=(a+))\1/, "baa", true, "aa"],
    [/(?<=(a))b/, "ab", true, "a"],
    [/^(a|b)+$/, "aba", true, "a"],
    [/(é)(x)?/u, "é", true, "é"],
    [/(?<digit>\d)(\k<digit>)/, "22", true, "2"],
  ]) {
    same(re.test(subject), result);
    same(RegExp.$1, group);
  }
  const sticky = /([ab])?/y;
  sticky.lastIndex = 1;
  same([sticky.test("xz"), sticky.lastIndex, RegExp.lastMatch, RegExp.$1], [true, 1, "", ""]);
  sticky.lastIndex = 5;
  same([sticky.test("xz"), sticky.lastIndex], [false, 0]);
  const overridden = /a/;
  let calls = 0;
  overridden.exec = () => { calls++; return null; };
  same([overridden.test("a"), calls], [false, 1]);
  return "regexp spans ok";
})()
