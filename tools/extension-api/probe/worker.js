// Lists the functions and events of `chrome`, and sends the list to `api.py`.
const found = {};
const isEvent = (value) => typeof value === "object" && typeof value.addListener === "function";
const look = (value, path, depth) => {
    // Names from prototypes too: some parts of Chrome's API are objects of a class.
    const names = new Set();
    for (let it = value; it && it !== Object.prototype; it = Object.getPrototypeOf(it)) {
        for (const name of Object.getOwnPropertyNames(it)) names.add(name);
    }
    for (const name of names) {
        if (name === "constructor") continue;
        let member;
        try {
            member = value[name];
        } catch {
            continue;
        }
        const full = path ? `${path}.${name}` : name;
        if (typeof member === "function") {
            // Those that `api.js` has only so that nobody stumbles over them.
            found[full] = String(member).includes("Sanderling does not support") ? "stub" : "function";
        } else if (member && typeof member === "object") {
            if (isEvent(member)) found[full] = "event";
            else if (depth < 3) look(member, full, depth + 1);
        }
    }
};
look(chrome, "", 0);
fetch("http://127.0.0.1:8733/", { method: "POST", body: JSON.stringify(found) });
