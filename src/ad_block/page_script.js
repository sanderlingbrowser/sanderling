// What filters such as `example.com##+js(set, name, value)` do in a page. Runs before the page's
// own scripts, on the few sites that have such filters. The names and arguments are those of uBlock
// Origin's scriptlets, <https://github.com/gorhill/uBlock/wiki/Resources-Library>. This is a new
// implementation of those that the lists use.
//
// The browser calls it with a list of filters, each a list of the name and the arguments.
(filters) => {
    "use strict";
    const { Reflect, Proxy, Object, String, RegExp, Error, ReferenceError } = window;
    const { apply, get, getOwnPropertyDescriptor, defineProperty } = Reflect;
    const documentPrototype = Document.prototype;
    const currentScript = getOwnPropertyDescriptor(documentPrototype, "currentScript").get;
    const textOf = getOwnPropertyDescriptor(Node.prototype, "textContent").get;
    const nothing = () => {};

    // A text to look for, or a regular expression between slashes. `!` in front turns it around.
    const matcher = (pattern = "") => {
        const isNot = pattern.startsWith("!");
        if (isNot) pattern = pattern.slice(1);
        const [, regex, flags] = /^\/(.+)\/([a-z]*)$/.exec(pattern) ?? [];
        const test = RegExp.prototype.test;
        const expression = regex && new RegExp(regex, flags.replace("g", ""));
        return (text) =>
            (expression ? apply(test, expression, [text]) : text.includes(pattern)) !== isNot;
    };

    // A function that looks like the one in its place.
    const wrap = (owner, name, call) => {
        const original = owner[name];
        owner[name] = new Proxy(original, { apply: call });
    };

    // An error that ends a script, and that the page's own handlers do not get to see.
    const secret = "stopped " + Math.random().toString(36).slice(2);
    const stop = () => {
        throw new ReferenceError(secret);
    };
    let isQuiet = false;
    const keepQuiet = () => {
        if (isQuiet) return;
        isQuiet = true;
        window.addEventListener(
            "error",
            (event) => {
                if (event.message.includes(secret)) {
                    event.stopImmediatePropagation();
                    event.preventDefault();
                }
            },
            true,
        );
    };

    // Calls `found(owner, name)` for the last part of a path such as `a.b.c`, once `a.b` exists.
    const follow = (path, found, owner = window) => {
        const dot = path.indexOf(".");
        if (dot < 0) return found(owner, path);
        const name = path.slice(0, dot);
        const rest = path.slice(dot + 1);
        const isObject = (value) =>
            value !== null && (typeof value === "object" || typeof value === "function");
        let value = owner[name];
        if (isObject(value)) return follow(rest, found, value);
        const old = getOwnPropertyDescriptor(owner, name);
        if (old && !old.configurable) return;
        defineProperty(owner, name, {
            configurable: true,
            enumerable: true,
            get: () => value,
            set: (next) => {
                value = next;
                if (isObject(next)) follow(rest, found, next);
            },
        });
    };

    // Calls `check` each time something is read, and `onWrite` when it is written.
    const watch = (path, check, onWrite = nothing) =>
        follow(path, (owner, name) => {
            // It can be inherited, as `document.createElement` is.
            let holder = owner;
            while (holder && !getOwnPropertyDescriptor(holder, name)) {
                holder = Object.getPrototypeOf(holder);
            }
            const old = holder && getOwnPropertyDescriptor(holder, name);
            if (old && holder === owner && !old.configurable) return;
            const isPlain = !old || "value" in old;
            let value = old?.value;
            defineProperty(owner, name, {
                configurable: true,
                enumerable: old?.enumerable ?? true,
                get() {
                    check();
                    return isPlain ? value : old.get && apply(old.get, this, []);
                },
                set(next) {
                    onWrite();
                    if (isPlain) value = next;
                    else if (old.set) apply(old.set, this, [next]);
                },
            });
        });

    const constants = {
        undefined: undefined,
        null: null,
        true: true,
        false: false,
        "": "",
        "''": "",
        noopFunc: nothing,
        trueFunc: () => true,
        falseFunc: () => false,
        emptyObj: {},
        "{}": {},
        emptyArr: [],
        "[]": [],
    };
    const cookie = getOwnPropertyDescriptor(documentPrototype, "cookie");

    const actions = {
        set(path, text) {
            const isKnown = Object.hasOwn(constants, text);
            if (!isKnown && !/^-?\d+$/.test(text)) return;
            const value = isKnown ? constants[text] : Number(text);
            follow(path, (owner, name) => {
                const old = getOwnPropertyDescriptor(owner, name);
                if (old && !old.configurable) {
                    if (old.writable) owner[name] = value;
                    return;
                }
                defineProperty(owner, name, {
                    configurable: false,
                    enumerable: old?.enumerable ?? true,
                    get: () => value,
                    set: nothing,
                });
            });
        },

        // Ends the scripts in the page with this text when they use something.
        "abort-current-script"(path, text) {
            const matches = matcher(text);
            keepQuiet();
            watch(path, () => {
                const script = apply(currentScript, document, []);
                if (script && !script.src && matches(apply(textOf, script, []))) stop();
            });
        },

        // Ends scripts that use something, by the functions and files that they are in.
        "abort-on-stack-trace"(path, text) {
            const matches = matcher(text);
            keepQuiet();
            watch(path, () => {
                const [own, ...lines] = new Error().stack.trim().split("\n");
                const fileOf = (line) => line.slice(line.lastIndexOf("@")).replace(/:\d+:\d+$/, "");
                const here = document.location.href.split("#")[0];
                const calls = lines
                    .filter((line) => fileOf(line) !== fileOf(own))
                    .map((line) => {
                        const at = line.lastIndexOf("@");
                        const file = line.slice(at + 1).replace(here + ":", "inlineScript:");
                        return at > 0 ? line.slice(0, at) + " " + file : file;
                    });
                if (calls.length && matches(calls.join("\t"))) stop();
            });
        },

        "abort-on-property-write"(path) {
            keepQuiet();
            watch(path, nothing, stop);
        },

        "addEventListener-defuser"(type, handler) {
            const [isType, isHandler] = [matcher(type), matcher(handler)];
            wrap(EventTarget.prototype, "addEventListener", (original, target, args) => {
                const [type, handler] = args;
                const text = typeof handler === "function" ? handler : handler?.handleEvent;
                if (isType(String(type)) && isHandler(String(text))) return;
                return apply(original, target, args);
            });
        },

        "no-setTimeout-if"(text) {
            const matches = matcher(text);
            wrap(window, "setTimeout", (original, target, args) => {
                if (matches(String(args[0]))) args = [nothing, args[1]];
                return apply(original, target, args);
            });
        },

        "no-fetch-if"(text) {
            const matches = matcher(text);
            wrap(window, "fetch", (original, target, args) => {
                const address = args[0]?.url ?? args[0];
                if (matches(String(address))) return Promise.resolve(new Response(""));
                return apply(original, target, args);
            });
        },

        "no-xhr-if"(text) {
            const matches = matcher(text);
            wrap(XMLHttpRequest.prototype, "open", (original, target, args) => {
                if (matches(String(args[1]))) args = [args[0], "data:,"];
                return apply(original, target, args);
            });
        },

        "prevent-innerHTML"(selector, text) {
            const matches = matcher(text);
            const { get, set } = getOwnPropertyDescriptor(Element.prototype, "innerHTML");
            const change = new Proxy(set, {
                apply(original, element, args) {
                    if (element.matches(selector) && matches(String(args[0]))) return;
                    return apply(original, element, args);
                },
            });
            defineProperty(Element.prototype, "innerHTML", {
                configurable: true,
                enumerable: true,
                get,
                set: change,
            });
        },

        "set-cookie"(name, value, path) {
            if (("; " + apply(cookie.get, document, [])).includes(`; ${name}=`)) return;
            apply(cookie.set, document, [`${name}=${value}; path=${path || "/"}`]);
        },

        "cookie-remover"(name) {
            const ends = ["", "; domain=" + location.hostname];
            const site = location.hostname.split(".").slice(-2).join(".");
            const clear = () => {
                for (const end of [...ends, "; domain=" + site]) {
                    apply(cookie.set, document, [`${name}=; path=/; max-age=0${end}`]);
                }
            };
            clear();
            window.addEventListener("beforeunload", clear);
        },

        "set-local-storage-item"(name, value) {
            if (value === "$remove$") localStorage.removeItem(name);
            else localStorage.setItem(name, value);
        },

        // Goes on doing so, as the filters ask for with `stay`.
        "remove-attr"(names, selector) {
            const clear = () => {
                for (const name of names.split("|")) {
                    for (const element of document.querySelectorAll(selector || `[${name}]`)) {
                        element.removeAttribute(name);
                    }
                }
            };
            clear();
            new MutationObserver(clear).observe(document, {
                attributes: true,
                attributeFilter: names.split("|"),
                childList: true,
                subtree: true,
            });
        },
    };
    const others = {
        "set-constant": "set",
        acs: "abort-current-script",
        acis: "abort-current-script",
        "abort-current-inline-script": "abort-current-script",
        aost: "abort-on-stack-trace",
        aopw: "abort-on-property-write",
        aeld: "addEventListener-defuser",
        "prevent-addEventListener": "addEventListener-defuser",
        nostif: "no-setTimeout-if",
        "prevent-setTimeout": "no-setTimeout-if",
        "prevent-fetch": "no-fetch-if",
        "prevent-xhr": "no-xhr-if",
        // The page has not run yet, so it need not load again to see the cookie.
        "set-cookie-reload": "set-cookie",
        "remove-cookie": "cookie-remover",
        ra: "remove-attr",
    };

    for (const [name, ...args] of filters) {
        try {
            actions[others[name] ?? name]?.(...args);
        } catch {
            // The others may still work.
        }
    }
}
