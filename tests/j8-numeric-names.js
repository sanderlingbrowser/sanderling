// Insert this case into bench_shapes.CASES on both the control and the trial.
(() => {
    "use strict";
    function eq(got, want, where) {
        if (!Object.is(got, want)) throw Error(where + " expected " + String(want) + ", got " + String(got));
    }
    function same(got, want, where) {
        eq(got.length, want.length, where + " count");
        for (let i = 0; i < want.length; i++) eq(got[i], want[i], where + " " + i);
    }
    function iteration(o) {
        const seen = [];
        for (const name in o) seen.push(name);
        return seen;
    }
    function data(o, expected) {
        const keys = Object.keys(o);
        same(keys, expected, "keys");
        same(iteration(o), expected, "for-in");
        same(Object.values(o), expected.map(k => o[k]), "values");
        const entries = Object.entries(o);
        eq(entries.length, expected.length, "entries count");
        for (let i = 0; i < entries.length; ++i) {
            same(entries[i], [expected[i], o[expected[i]]], "entry");
        }
        keys[0] = "overwritten";
        keys.push("extra");
        same(Object.keys(o), expected, "fresh keys");
    }

    const marker = Symbol("ignore");
    const names = ["z", "0.1.0-preview.7", "01", "00", "1.0", "1e0", "1e+2", "0x10",
                   "3 ", "2x", "3\u0000x", "4\u0661", "-0", "+1", "", "4294967295",
                   "4294967296", "9007199254740993", "99999999999999999999999999999"];
    const row = {};
    for (let i = 0; i < names.length; ++i) row[names[i]] = i;
    row[marker] = -1;
    Object.defineProperty(row, "9hidden", { value: 2 });
    for (let i = 0; i < 1024; ++i) {
        row["01"] = i;
        eq(Object.keys(row).length, names.length, "warm length");
        eq(Object.keys(row)[1], "0.1.0-preview.7", "warm order");
    }
    data(row, names);
    same(Object.getOwnPropertyNames(row), [...names, "9hidden"], "own names");
    same(Reflect.ownKeys(row), [...names, "9hidden", marker], "symbol order");
    same(Object.keys(row), names, "all names cache isolation");

    // 2^32 - 2 is the largest array index. The next decimal string stays
    // among the ordinary keys. Each new index invalidates insertion order.
    row["4294967294"] = "max";
    data(row, ["4294967294", ...names]);
    row["10"] = "ten";
    row["2"] = "two";
    row["0"] = "zero";
    Object.defineProperty(row, "1", { value: 42 });
    data(row, ["0", "2", "10", "4294967294", ...names]);
    same(Object.getOwnPropertyNames(row), ["0", "1", "2", "10", "4294967294", ...names, "9hidden"], "index boundary");
    const dict = Object.create(null);
    dict["01"] = 1;
    dict["1v"] = 2;
    dict["00"] = 3;
    data(dict, ["01", "1v", "00"]);
    delete dict["1v"];
    dict["1v"] = 4;
    data(dict, ["01", "00", "1v"]);
    Object.defineProperty(dict, "01", { enumerable: false });
    data(dict, ["00", "1v"]);
    const duplicate = JSON.parse('{"2v":1,"a":2,"2v":3,"02":4}');
    data(duplicate, ["2v", "a", "02"]);
    eq(duplicate["2v"], 3, "last value wins");
    const child = Object.create({ "01": 1, "5x": 2, "7": 3 });
    child["2z"] = 4;
    Object.defineProperty(child, "01", { value: 5 });
    same(Object.keys(child), ["2z"], "own only");
    same(iteration(child), ["2z", "7", "5x"], "prototype and shadow");

    for (const method of ["values", "entries"]) {
        let reads = 0;
        const o = { get "1v"() { ++reads; delete this["02"]; this["3new"] = 10; return 7; }, "02": 9 };
        same(Object.keys(o), ["1v", "02"], "accessor names");
        eq(reads, 0, "getter skipped");
        const result = Object[method](o);
        eq(result.length, 1, "snapshot before getter");
        if (method === "values") eq(result[0], 7, "getter value");
        else same(result[0], ["1v", 7], "getter pair");
        eq(reads, 1, "getter once");
        same(Object.keys(o), ["1v", "3new"], "after getter");
    }
    const log = [];
    const proxy = new Proxy({ "0": 0, "2": 2, "01": 1, "4294967295": 5, [marker]: 6 }, {
        ownKeys() { log.push("keys"); return ["4294967295", "2", marker, "01", "0"]; },
        getOwnPropertyDescriptor(target, key) {
            log.push(key);
            return Object.getOwnPropertyDescriptor(target, key);
        },
        get() { throw Error("proxy value read"); }
    });
    same(Object.keys(proxy), ["4294967295", "2", "01", "0"], "proxy order");
    same(log, ["keys", "4294967295", "2", "01", "0"], "proxy effects");
    let rejected = false;
    try { Object.keys(new Proxy({}, { ownKeys() { return ["1v", "1v"]; } })); }
    catch (err) { rejected = err instanceof TypeError; }
    eq(rejected, true, "duplicate proxy names");
    return "numeric names ok";
})()
