// Alternate a hot leaf and hot callers, then change targets and unwind them.
(() => {
    "use strict";
    let cleanups = 0;
    let reads = 0;
    const marker = {};
    const row = {
        a: 1, b: 2, c: 3, d: 4,
        e: 5, f: 6, g: 7, h: 8,
        i: 9, j: 10, k: 11, l: 12,
        m: 13, n: 14, o: 15, p: 16
    };
    function subtotal(r, loops) {
        let result = 0;
        for (let i = 0; i < loops; ++i) {
            result += r.a * 1 + r.b * 2 + r.c * 3 + r.d * 4;
            result += r.e * 5 + r.f * 6 + r.g * 7 + r.h * 8;
            result += r.i * 9 + r.j * 10 + r.k * 11 + r.l * 12;
            result += r.m * 13 + r.n * 14 + r.o * 15 + r.p * 16;
        }
        return result;
    }
    const model = { subtotal, tax: 7 };
    function price(m, count) {
        return m.subtotal(row, count) + m.tax;
    }
    function sum(m, count, width) {
        let total = 0;
        try {
            for (let i = 0; i < count; ++i)
                total += price(m, width);
        } finally {
            ++cleanups;
        }
        return total;
    }
    function check(count, width, each) {
        if (sum(model, count, width) !== count * (each * width + model.tax))
            throw new Error("wrong total");
    }
    for (let i = 0; i < 8; ++i) {
        check(64, 512, 1496);
        check(32768, 1, 1496);
    }
    model.subtotal = function (r, loops) {
        return subtotal(r, loops) + this.tax * loops;
    };
    check(16384, 1, 1503);
    Object.defineProperty(row, "p", { configurable: true, get() {
        ++reads;
        if (reads === 3000) throw marker;
        return 17;
    } });
    try {
        sum(model, 1024, 4);
        throw new Error("missing exception");
    } catch (err) {
        if (err !== marker) throw err;
    }
    check(2048, 2, 1519);
    if (cleanups !== 19 || reads !== 7096) throw new Error("lost cleanup or getter");
    Object.defineProperty(row, "p", { value: 16 });
    model.subtotal = subtotal;
    check(1024, 4, 1496);
    return "frames ok";
})()
