"use strict";
// What some native functions do, for machine code: see `Twin`. `this` is an array, `n` its length at first, `f` a function of a script that is called with
// `undefined` as `this`. Nothing but what the arguments give may be used here: a page can change everything else.
// What is written to `out[…]` and `to[…]` first is a new element whatever lists inherit from: see `Executor::DEFINES`.
[
  function forEach(f, n) {
    for (let i = 0; i < n; i++) {
      const v = this[i];
      if (v !== undefined || i in this) f(v, i, this);
    }
  },
  function map(f, n, out) {
    for (let i = 0; i < n; i++) {
      const v = this[i];
      if (v !== undefined || i in this) out[i] = f(v, i, this);
    }
    if (out.length !== n) out.length = n;
    return out;
  },
  function filter(f, n, out) {
    let k = 0;
    for (let i = 0; i < n; i++) {
      const v = this[i];
      if ((v !== undefined || i in this) && f(v, i, this)) out[k++] = v;
    }
    return out;
  },
  function some(f, n) {
    for (let i = 0; i < n; i++) {
      const v = this[i];
      if ((v !== undefined || i in this) && f(v, i, this)) return true;
    }
    return false;
  },
  function every(f, n) {
    for (let i = 0; i < n; i++) {
      const v = this[i];
      if ((v !== undefined || i in this) && !f(v, i, this)) return false;
    }
    return true;
  },
  function find(f, n) {
    for (let i = 0; i < n; i++) {
      const v = this[i];
      if (f(v, i, this)) return v;
    }
  },
  function findIndex(f, n) {
    for (let i = 0; i < n; i++) if (f(this[i], i, this)) return i;
    return -1;
  },
  function reduce(f, n, r, i) {
    for (; i < n; i++) {
      const v = this[i];
      if (v !== undefined || i in this) r = f(r, v, i, this);
    }
    return r;
  },
  // `from` has the elements, none of which is undefined: runs of eight are sorted by putting each element in its place, and then merged.
  // The later one is always asked about first, as the native function does: functions that only say yes or no change nothing so.
  function sort(f, n, from) {
    // The lists that take turns have all their elements before the callback runs: assignments find them there.
    let to = [];
    if (n > 8) for (let i = 0; i < n; i++) to[i] = from[i];
    // Many lists are in order already, or the other way round, and are done then. Up to `run` nothing is asked again.
    let run = 1;
    if (n > 1) {
      if (+f(from[1], from[0]) < 0) {
        run = 2;
        while (run < n && +f(from[run], from[run - 1]) < 0) run++;
        for (let i = 0, j = run - 1; i < j; i++, j--) {
          const v = from[i];
          from[i] = from[j];
          from[j] = v;
        }
      } else {
        run = 2;
        while (run < n && !(+f(from[run], from[run - 1]) < 0)) run++;
      }
    }
    if (run >= n) {
      for (let i = 0; i < n; i++) this[i] = from[i];
      return this;
    }
    for (let start = 0; start < n; start += 8) {
      const end = start + 8 < n ? start + 8 : n;
      for (let i = start + 1 < run ? run : start + 1; i < end; i++) {
        const v = from[i];
        let j = i - 1;
        while (j >= start && +f(v, from[j]) < 0) {
          from[j + 1] = from[j];
          j--;
        }
        from[j + 1] = v;
      }
    }
    for (let width = 8; width < n; width *= 2) {
      for (let start = 0; start < n; start += 2 * width) {
        const middle = start + width < n ? start + width : n, end = middle + width < n ? middle + width : n;
        let i = start, j = middle, k = start;
        // Two runs in order already need no more than this.
        if (j < end && +f(from[j], from[j - 1]) < 0) while (i < middle && j < end) to[k++] = +f(from[j], from[i]) < 0 ? from[j++] : from[i++];
        while (i < middle) to[k++] = from[i++];
        while (j < end) to[k++] = from[j++];
      }
      const last = from;
      from = to;
      to = last;
    }
    for (let i = 0; i < n; i++) this[i] = from[i];
    return this;
  },
  // What a proxy does if its handler, which is `this` here, has a function of a script for it. `check` is one of `ProxyChecks`.
  function get(target, key, proxy, check) {
    return check(target, key, this.get(target, key, proxy));
  },
  function set(target, key, value, proxy, check) {
    check(target, key, value, this.set(target, key, value, proxy), proxy);
  },
  // Only when the callback cannot observe the index and the array.
  function everyValue(f, n) {
    for (let i = 0; i < n; i++) {
      const v = this[i];
      if ((v !== undefined || i in this) && !f(v)) return false;
    }
    return true;
  },
];
