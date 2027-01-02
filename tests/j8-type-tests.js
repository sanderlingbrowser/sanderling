// The dynamic right operand uses the ordinary string comparison as a reference.
(() => {
    function check(ok, message) { if (!ok) throw new Error(message); }
    function scalar(value) {
        return [typeof value === "number", "string" == typeof value,
            "symbol" === typeof value, typeof value == "boolean", typeof value === "bigint"];
    }
    function branches(value) {
        let bits = 0;
        if ("number" !== typeof value) bits |= 1;
        if (typeof value != "string") bits |= 2;
        if (typeof value !== "symbol") bits |= 4;
        if ("boolean" != typeof value) bits |= 8;
        if (typeof value != "bigint") bits |= 16;
        return bits;
    }
    const kinds = ["number", "string", "symbol", "boolean", "bigint"];
    const revoked = Proxy.revocable(function () {}, {});
    revoked.revoke();
    const inputs = [true, false, 0, -0, NaN, Infinity, 1.5, "", "a", Symbol(), 0n,
        null, undefined, Object(1n), Object("s"), Object(true), {}, [], function () {}, revoked.proxy];
    for (let i = 0; i < 4000; ++i) {
        const v = inputs[i % inputs.length], got = scalar(v);
        let bits = 0;
        for (let n = 0; n < kinds.length; ++n) {
            const expected = typeof v === kinds[n];
            check(got[n] === expected, "value comparison");
            if (!expected) bits |= 1 << n;
        }
        check(branches(v) === bits, "branch comparison");
    }
    check(typeof (missingTypeComparisonName) !== "number", "missing binding");
    let tdz = false;
    try { typeof lexical === "boolean"; let lexical; } catch (e) { tdz = e instanceof ReferenceError; }
    check(tdz, "temporal dead zone");
    const marker = {};
    let reads = 0;
    const obj = { get value() { ++reads; if (reads === 2) throw marker; return true; } };
    check("boolean" === typeof obj.value, "getter result");
    let propagated = false;
    try { if (typeof obj.value === "string") throw new Error("unexpected value"); }
    catch (e) { propagated = e === marker; }
    check(propagated && reads === 2, "getter count and thrown identity");
    check((typeof 1 === "\ud800") === false, "non-type literal");
    return "type comparisons ok";
})()
