(() => {
    "use strict";
    function check(test, why) { if (!test) throw new Error(why); }
    function caught(f) {
        try { f(); } catch (e) { return e; }
        throw Error("missing exception");
    }
    const fault = {}, closeFault = {};
    function stream(log, fail) {
        let n = 0;
        return { [Symbol.iterator]() {
            log.push("iter");
            return {
                next() {
                    log.push("next");
                    if (fail === "next") throw fault;
                    if (fail === "result") return 1;
                    const value = ++n;
                    return {
                        get done() { log.push("done"); if (fail === "done") throw fault; return value > 2; },
                        get value() { log.push("value"); if (fail === "value") throw fault; return value; }
                    };
                },
                get return() {
                    log.push("close");
                    if (fail === "close-get") throw closeFault;
                    return function() {
                        log.push("return");
                        if (fail === "close-call") throw closeFault;
                        return fail === "close-result" ? 0 : {};
                    };
                }
            };
        }};
    }
    let log = [], sum = 0;
    for (const n of stream(log)) { if (n === 1) continue; sum += n; }
    check(sum === 2 && log.join() === "iter,next,done,value,next,done,value,next,done", "natural exhaustion and continue");
    for (const kind of ["next","done","value"]) {
        log = [];
        check(caught(() => { for (const n of stream(log,kind)) throw Error(String(n)); }) === fault && !log.includes("close"), kind);
    }
    log = [];
    check(caught(() => { for (const n of stream(log,"result")) throw Error(String(n)); }) instanceof TypeError && !log.includes("close"), "result type");
    log = [];
    for (const n of stream(log)) { check(n === 1, "break value"); break; }
    check(log.join() === "iter,next,done,value,close,return", "break closes once");
    function first(xs) { for (const n of xs) return n; }
    log = [];
    check(first(stream(log)) === 1 && log.join() === "iter,next,done,value,close,return", "return closes once");
    for (const mode of ["close-get","close-call","close-result"]) {
        log = [];
        const error = caught(() => { for (const n of stream(log,mode)) break; });
        check((mode === "close-result" ? error instanceof TypeError : error === closeFault) && log.includes("close"), "abrupt close");
        log = [];
        check(caught(() => { for (const n of stream(log,mode)) throw fault; }) === fault && log.includes("close"), "original throw wins");
    }
    log = [];
    const sink = { set value(n) { throw fault; } };
    check(caught(() => { for (sink.value of stream(log)) {} }) === fault && log.slice(-2).join() === "close,return", "throw during binding");
    let outer = [], inner = [];
    again: for (const x of stream(outer)) {
        for (const y of stream(inner)) { if (x === 1) continue again; break again; }
    }
    check(outer.filter(s => s === "return").length === 1 && inner.filter(s => s === "return").length === 2, "labelled exits");
    log = [];
    for (const n of stream(log)) {
        try { break; } finally { if (n === 1) continue; }
    }
    check(log.join() === "iter,next,done,value,next,done,value,close,return", "finally overrides break");
    function* suspended(xs) { try { for (const n of xs) yield n; } finally { log.push("finally"); } }
    log = [];
    let g = suspended(stream(log));
    check(g.next().value === 1 && g.return(8).value === 8 && log.slice(-3).join() === "close,return,finally", "generator return");
    log = [];
    g = suspended(stream(log)); g.next();
    check(caught(() => g.throw(fault)) === fault && log.slice(-3).join() === "close,return,finally", "generator throw");
    const a = [1,,3], got = [];
    for (const x of a) { got.push(x); if (x === 1) a.push(4); }
    check(got.length === 4 && got.join() === "1,,3,4", "changing array");
    let chars = "";
    for (const c of "a😀z") chars += c.length;
    check(chars === "121", "code points");
    let pair = "";
    for (const [k,v] of new Map([["a",1],["b",2]])) pair += k+v;
    let lit = 0;
    for (const n of [5,7]) lit += n;
    check(pair === "a1b2" && lit === 12, "entries and literal");

    if (typeof document !== "undefined") {
        globalThis.forOfAsyncState = "pending";
        (async () => {
            let closed = 0, seen = 0;
            const it = { [Symbol.asyncIterator]() { return this; },
                async next() { return {done:false,value:3}; },
                async return() { ++closed; return {}; } };
            for await (const n of it) { seen = n; break; }
            globalThis.forOfAsyncState = seen === 3 && closed === 1 ? "ok" : "wrong async close";
        })().catch(e => { globalThis.forOfAsyncState = String(e); });
    }
    return "for of steps ok";
})()
