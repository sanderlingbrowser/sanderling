(() => {
    "use strict";
    function box(parent, id, css, tag = "div") {
        const element = document.createElement(tag);
        element.id = id;
        element.style.cssText = css;
        parent.appendChild(element);
        return element;
    }
    const root = box(document.body, "root",
        "position:absolute;left:13.25px;top:11px;width:660px;font:14px/18px monospace");
    const panel = box(root, "panel",
        "position:relative;width:241.5px;padding:7.25px 12px;border:3px solid");
    const lead = box(panel, "lead", "height:15px");
    const article = box(panel, "article", "width:80%;padding:4px;border:1px solid");
    const inner = box(article, "inner",
        "margin:3px 4px;width:65%;height:18.5px;border:2px solid;padding:3px");
    const absolute = box(article, "absolute",
        "position:absolute;right:2.25px;top:21%;width:27%;height:13px;padding:2px");
    const fixed = box(panel, "fixed",
        "position:fixed;left:41px;top:29px;width:76px;height:24px");
    const floating = box(article, "float",
        "float:left;width:43px;height:33px;border:1px solid;margin-right:5px");
    const inline = box(article, "inline", "border:1px solid;padding:0 2px", "span");
    inline.append("one", document.createElement("br"), "two", document.createElement("br"), "three");
    const clear = box(article, "clear", "clear:both;height:3px");
    const vertical = box(panel, "vertical",
        "writing-mode:vertical-rl;direction:rtl;width:110px;height:58px;padding:4px;border:2px solid");
    const logical = box(vertical, "logical",
        "inline-size:70%;block-size:37px;margin:3px 4px;border:1px solid");
    const scroller = box(root, "scroller",
        "position:relative;width:181px;height:97px;overflow:auto;border:4px solid;padding:5px");
    const track = box(scroller, "track", "width:350px;height:310px;padding-top:17px");
    const sticky = box(track, "sticky",
        "position:sticky;top:6px;left:9px;width:84px;height:21px;border:2px solid");
    const item = box(track, "item", "margin:80px 0 0 95px;width:54px;height:31px");
    const holder = box(root, "holder", "display:contents");
    const child = box(holder, "child", "width:117px;height:22px;margin:3px");

    // Each read starts with the named API before any other geometry lookup.
    const rows = [];
    const rect = r => [r.left, r.top, r.width, r.height, r.right, r.bottom];
    const rects = el => Array.from(el.getClientRects(), rect);
    const parentName = parent => parent ? parent.id || parent.tagName : null;
    function read(stage, el, first = "bounds") {
        let value;
        if (first === "bounds") value = rect(el.getBoundingClientRect());
        else if (first === "rects") value = rects(el);
        else if (first === "offsetParent") value = parentName(el.offsetParent);
        else value = el[first];
        rows.push([stage, el.id, first, value,
            rect(el.getBoundingClientRect()), rects(el),
            [el.offsetWidth, el.offsetHeight, el.offsetLeft, el.offsetTop, parentName(el.offsetParent)],
            [el.clientWidth, el.clientHeight, el.clientLeft, el.clientTop],
            [el.scrollWidth, el.scrollHeight, el.scrollLeft, el.scrollTop]]);
    }

    read("initial", inner, "offsetWidth");
    read("initial", absolute);
    read("viewport", fixed, "offsetHeight");
    read("initial", inline, "rects");
    read("initial", floating);
    read("initial", clear);
    read("rl", logical);
    vertical.style.writingMode = "vertical-lr";
    read("lr", logical, "offsetLeft");
    vertical.style.writingMode = "horizontal-tb";
    read("rtl", logical, "offsetTop");
    floating.style.cssFloat = "right";
    read("right", inline, "rects");
    read("right", floating);
    article.style.position = "relative";
    read("relative", absolute, "offsetParent");
    panel.style.transformOrigin = "19px 11px";
    panel.style.transform = "translate(7.25px, -3.5px) scale(1.25, 0.75)";
    read("scaled", absolute);
    read("scaled", fixed);
    read("scaled", inline, "rects");
    panel.style.transform = "rotate(7deg)";
    read("rotated", inner, "offsetHeight");
    read("rotated", fixed);
    panel.style.transform = "none";
    read("restored", fixed);
    read("before", scroller, "scrollHeight");
    read("before", sticky);
    scroller.scrollTop = 69;
    scroller.scrollLeft = 34;
    read("scrolled", sticky);
    read("scrolled", item);
    track.style.paddingTop = "44px";
    read("shift", sticky, "offsetTop");
    read("shift", scroller);
    track.style.cssText = "width:120px;height:75px";
    item.style.display = "none";
    read("shrink", scroller, "scrollWidth");
    read("shrink", sticky);
    read("hidden", item);
    item.style.display = "block";
    read("shown", item, "offsetHeight");
    read("contents", child);
    holder.style.cssText = "display:block;position:relative;padding:9px";
    read("block", child, "offsetParent");
    panel.style.display = "none";
    read("ancestor-hidden", inner, "offsetWidth");
    read("ancestor-hidden", inline, "rects");
    panel.style.display = "block";
    read("ancestor-shown", inner, "clientWidth");
    child.remove();
    read("detached", child);
    article.appendChild(child);
    read("reparented", child);

    // Vary both ancestor position and child size without yielding a frame.
    const order = ["bounds", "offsetHeight", "rects", "offsetWidth", "offsetLeft", "offsetTop"];
    for (let i = 0; i < 18; ++i) {
        lead.style.height = (9 + i * 1.25) + "px";
        panel.style.width = (225 + (i * 17) % 53) + "px";
        inner.style.height = (19 + i % 5) + "px";
        read(i, inner, order[i % order.length]);
        if (i % 3 === 0) read(i, absolute, "offsetLeft");
    }
    const fixedRows = rows.filter(([stage, id]) => id === "fixed" && (stage === "viewport" || stage === "restored"));
    if (fixedRows.length !== 2 || fixedRows.some(row => row[4].slice(0, 4).join() !== "41,29,76,24")) {
        throw Error("Fixed geometry changed after restoring the viewport as its containing block");
    }
    const removed = rows.filter(([stage]) => stage === "hidden" || stage === "detached");
    if (removed.length !== 2 || removed.some(row => row[5].length || row[4].some(value => value !== 0))) {
        throw Error("A hidden or detached box retained a rectangle");
    }
    const moved = rows.filter(([stage, id]) => typeof stage === "number" && id === "inner");
    if (moved.length !== 18 || moved.some(([i, , , , bounds, , offset]) =>
        bounds[0] !== 37.25 || bounds[1] !== 38.25 + i * 1.25 || bounds[3] !== 29 + i % 5 || offset[4] !== "article")) {
        throw Error("A geometry read used stale coordinates after resizing an ancestor");
    }
    return JSON.stringify({
        columns: ["stage", "id", "first", "value", "bounds", "rects", "offset", "client", "scroll"],
        rect: ["left", "top", "width", "height", "right", "bottom"],
        metrics: ["width", "height", "left", "top"],
        offset: ["width", "height", "left", "top", "parent"],
        rows
    });
})()
