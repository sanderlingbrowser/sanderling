// Exercise Call and CallNamed before and after the same sites see new targets.
(() => {
    "use strict";
    function check(ok, where) { if (!ok) throw new Error(where); }
    function caught(f) {
        try { f(); } catch (e) { return e; }
        throw new Error("missing exception");
    }
    function direct(fn, a, b) { return fn(a, b); }
    function named(obj, a, b) { return obj.run(a, b); }
    const token = {}, row = { x: token };
    const read = Object.getOwnPropertyDescriptor;
    const box = { run: read, visible: 1 };
    function warm(n) {
        for (let i = 0; i < n; ++i) {
            const a = direct(read, row, "x"), b = named(box, row, "x");
            check(a !== b && a.value === token && b.value === token, "fresh descriptors");
        }
    }
    warm(24);

    // The native coerces its key, re-enters JS and can throw before assigning the result.
    let conversions = 0, cleanups = 0, kept = token;
    const bad = { [Symbol.toPrimitive]() {
        ++conversions;
        check(direct(read, row, "x").value === token, "reentry");
        throw token;
    } };
    function deep(n, key) {
        try { return n ? deep(n - 1, key) : named(box, row, key); }
        finally { ++cleanups; }
    }
    check(deep(192, "x").value === token, "deep result");
    check(caught(() => { kept = deep(192, bad); }) === token, "deep throw");
    check(kept === token && conversions === 1 && cleanups === 386, "unwind");
    check(caught(() => direct(read, null, "x")) instanceof TypeError, "direct throw");
    warm(8192);

    const enumerable = Object.prototype.propertyIsEnumerable;
    box.run = enumerable;
    check(named(box, "visible", 7) && !named(box, "x", 7), "receiver");
    check(caught(() => direct(enumerable, "visible", 7)) instanceof TypeError, "detached");
    check(enumerable.call(box, "visible") && enumerable.apply(row, ["x"]), "forward");
    check(Reflect.apply(enumerable, box, ["visible"]), "reflect");
    check(direct(enumerable.bind(row), "x", 0), "bound");
    box.run = Object.is;
    check(named(box, NaN, NaN) && !direct(box.run, 0, -0), "quick");
    box.run = function(a, b) { return this === box && a === row && b === "x" ? token : 0; };
    check(named(box, row, "x") === token, "script replacement");
    let gets = 0;
    Object.defineProperty(box, "run", { configurable: true, get() {
        if (++gets === 2) throw token;
        return read;
    } });
    check(named(box, row, "x").value === token, "accessor");
    check(caught(() => named(box, row, "x")) === token && gets === 2, "getter throw");
    Object.defineProperty(box, "run", { value: read, writable: true, configurable: true });
    warm(64);

    // A callable constructor must still see an ordinary call from inside a constructor.
    function Holder(v) {
        this.plain = direct(Boolean, v, 1);
        this.boxed = new Boolean(v);
        this.target = new.target;
    }
    const made = new Holder(0);
    check(made.plain === false && made.boxed instanceof Boolean && made.boxed.valueOf() === false && made.target === Holder, "construction");
    const xs = [2, 4, 6];
    check(xs.map((x, i) => x + i).join() === "2,5,8", "callback");

    const frame = document.createElement("iframe");
    document.body.append(frame);
    try {
        const other = frame.contentWindow;
        box.run = other.Object.getOwnPropertyDescriptor;
        check(other.Object !== Object, "separate realm");
        function foreign(obj, target) { return obj.run(target, "x"); }
        for (let i = 0; i < 32; ++i) {
            const a = foreign(box, row), b = direct(box.run, row, "x");
            check(a.value === token && b.value === token, "foreign arguments");
            check(Object.getPrototypeOf(a) === other.Object.prototype && Object.getPrototypeOf(b) === other.Object.prototype, "foreign allocation");
        }
        const fault = caught(() => foreign(box, null));
        check(fault instanceof other.TypeError && !(fault instanceof TypeError), "foreign error");
    } finally {
        frame.remove();
        box.run = read;
    }
    check(Object.getPrototypeOf(named(box, row, "x")) === Object.prototype, "realm restored");
    const firstReceiver = {}, outerReceiver = {};
    function accepts(value, index, array) {
        return this === firstReceiver && value === array[index] && arguments.length === 3;
    }
    const wrapped = accepts.bind(firstReceiver).bind(outerReceiver);
    function withPrefix(prefix, value, index, array) {
        return prefix === 17 && accepts.call(this, value, index, array);
    }
    const prefixed = withPrefix.bind(firstReceiver, 17).bind(outerReceiver);
    for (let i = 0; i < 600; ++i) {
        check([1, 2, 3].every(wrapped, outerReceiver), "innermost bound receiver");
        check([1, 2, 3].every(prefixed), "bound prefix");
    }
    const revoked = Proxy.revocable(wrapped, {});
    revoked.revoke();
    check(caught(() => [1].every(revoked.proxy)) instanceof TypeError, "revoked callback");
    return "native calls ok";
})()
