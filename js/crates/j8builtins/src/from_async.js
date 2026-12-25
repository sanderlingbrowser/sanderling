// The body of Array.fromAsync. What it needs is handed in, so that nothing a script replaced later can change it.
(function (asyncIterator, iterator, call, isConstructor, define, toObject, toLength, fail) {
  "use strict";
  const method = (items, symbol) => {
    const found = items[symbol];
    if (found === undefined || found === null) return undefined;
    if (typeof found !== "function") fail("The items' iterator method is not a function");
    return found;
  };
  return async (constructor, items, mapper, thisArg) => {
    if (mapper !== undefined && typeof mapper !== "function") fail("The mapping function is not a function");
    const own = isConstructor(constructor);
    let how = asyncIterator;
    let open = method(items, asyncIterator);
    if (open === undefined) {
      how = iterator;
      open = method(items, iterator);
    }
    let at = 0;
    let result;
    if (open !== undefined) {
      result = own ? new constructor() : [];
      const source = { __proto__: null, [how]: () => call(open, items) };
      for await (const item of source) {
        define(result, at, mapper === undefined ? item : await call(mapper, thisArg, item, at));
        at++;
      }
    } else {
      const from = toObject(items);
      const length = toLength(from.length);
      result = own ? new constructor(length) : [];
      if (!own) result.length = length;
      for (; at < length; at++) {
        const item = await from[at];
        define(result, at, mapper === undefined ? item : await call(mapper, thisArg, item, at));
      }
    }
    result.length = at;
    return result;
  };
})
