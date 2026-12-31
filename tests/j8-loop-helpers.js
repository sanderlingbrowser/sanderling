// A loop, a small wrapper and two leaf calls. Replace both a leaf and the
// wrapper itself after warming them, including in the middle of a call.
(function () {
    "use strict";
    function equal(got, expected) {
        if (!Object.is(got, expected)) throw Error(got + " vs " + expected);
    }
    function applies(n) { return (n & 1) === 0; }
    function charge(n) { return n + 1; }
    function lookup(n) { return applies(n) ? charge(n) : 0; }
    function sum(count) {
        let total = 0;
        for (let n = 0; n < count; ++n) total += lookup(n);
        return total;
    }

    for (let i = 0; i < 96; ++i) equal(sum(2048), 1048576);
    let seen = [];
    charge = n => { seen.push(n); return n - 1; };
    equal(sum(8), 8);
    equal(seen.join(), "0,2,4,6");
    charge = n => {
        if (n === 2) applies = x => x % 2 === 1;
        return n;
    };
    equal(sum(8), 17);
    function from(offset) { return function (n) { return offset + n; }; }
    lookup = from(1);
    equal(sum(8), 36);
    lookup = from(-2);
    equal(sum(8), 12);
    const marker = {};
    let exits = 0;
    lookup = n => {
        try {
            if (n === 5) throw marker;
            return n;
        } finally { ++exits; }
    };
    let caught;
    try { sum(8); } catch (error) { caught = error; }
    equal(caught, marker);
    equal(exits, 6);
    lookup = function (n) { return arguments.length + n; };
    equal(sum(256), 32896);
    return "helpers ok";
}())
