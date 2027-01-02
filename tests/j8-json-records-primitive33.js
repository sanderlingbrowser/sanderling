(() => {
    "use strict";
    function check(value, why) { if (!value) throw Error(why); }
    const text = '{"__proto__":1,"tag":"beta","x":false,"x":-0,"n":1e999,"u":"\\ud800","\\u0061":null}';
    const keys = "__proto__,tag,x,n,u,a";
    const copy = s => ("prefix" + s).slice(6);
    let last = null, setter = 0;
    Object.defineProperty(Object.prototype, "tag", {configurable:true, set() { ++setter; }});
    try {
        for (let i = 0; i < 48; ++i) {
            const o = JSON.parse(copy(text));
            check(o !== last && Object.getPrototypeOf(o) === Object.prototype, "fresh object and prototype");
            check(Object.keys(o).join() === keys && o.__proto__ === 1, "keys and own __proto__");
            check(Object.is(o.x, -0) && o.n === Infinity && o.u.charCodeAt(0) === 0xd800 && o.a === null, "values");
            for (const k of Object.keys(o)) {
                const d = Object.getOwnPropertyDescriptor(o, k);
                check(d.enumerable && d.writable && d.configurable, "descriptor " + k);
            }
            check(o.tag === "beta", "string field");
            delete o.tag;
            o.tag = "modified";
            Object.freeze(o);
            last = o;
        }
        check(setter === 48, "only the explicit post-delete assignment should call the setter");
    } finally {
        delete Object.prototype.tag;
    }
    // Hash-table replacement and equal-length texts with changing values.
    for (let pass = 0; pass < 4; ++pass) {
        for (let i = 0; i < 180; ++i) {
            const n = (i + pass * 47) % 180;
            const raw = JSON.stringify({s:String(1000 + n), n});
            const o = JSON.parse(copy(raw));
            check(o.s === String(1000 + n) && o.n === n, "replacement");
        }
    }
    for (let i = 0; i < 10; ++i) {
        const nested = JSON.parse('{"a":{"n":2},"b":[1],"c":[[4]],"c":null}');
        check(nested.a.n === 2 && nested.b[0] === 1 && nested.c === null, "nested results");
        nested.a.n = 9; nested.b[0] = 7;
        const ints = JSON.parse('{"12":1,"2":false,"b":3,"10":null}');
        check(Object.keys(ints).join() === "2,10,12,b", "index property order");
    }
    let conversions = 0;
    const input = {toString() { ++conversions; return copy(text); }};
    JSON.parse(input); JSON.parse(input);
    check(conversions === 2, "input coercion");
    const marker = {};
    try { JSON.parse({toString() { throw marker; }}); throw 0; } catch (e) { check(e === marker, "coercion exception"); }
    const source = '{"k":1.2300e+2,"s":"\\u0061"}';
    for (let i = 0; i < 5; ++i) JSON.parse(source);
    const calls = [];
    const revived = JSON.parse(source, (key, value, context) => {
        calls.push([key, context.source]);
        return key === "k" ? 76 : value;
    });
    check(revived.k === 76 && JSON.stringify(calls) === '[["k","1.2300e+2"],["s","\\"\\\\u0061\\""],["",null]]', "reviver source");
    try { JSON.parse(source, () => { throw marker; }); throw 0; } catch (e) { check(e === marker, "reviver exception"); }
    for (const bad of [text + "x", '{"a":01}', '{"a":1,}', '{"a":[]x}', '{"a":"\\u0x00"}']) {
        for (let i = 0; i < 3; ++i) {
            try { JSON.parse(bad); throw 0; } catch (e) { check(e instanceof SyntaxError, "invalid JSON"); }
        }
    }
    if (typeof document !== "undefined") {
        const frame = document.createElement("iframe");
        document.body.append(frame);
        try {
            const other = frame.contentWindow;
            for (let i = 0; i < 8; ++i) {
                const fresh = other.JSON.parse(text);
                check(Object.getPrototypeOf(fresh) === other.Object.prototype && fresh.tag === "beta", "foreign realm");
            }
        } finally { frame.remove(); }
    }
    return "json records ok";
})()
