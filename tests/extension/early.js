// On a page that could not be loaded. Blockers read this before anything else runs.
var early = location.ancestorOrigins.length;
addEventListener("DOMContentLoaded", () => {
    const frame = document.createElement("iframe");
    document.body.append(frame);
    early += ` ${frame.contentWindow.location.ancestorOrigins.length}`;
});
