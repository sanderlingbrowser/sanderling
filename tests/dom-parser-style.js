(() => {
  const parser = new DOMParser();
  function read(markup) {
    const doc = parser.parseFromString(markup, "text/html");
    const style = doc.body.firstElementChild.style;
    style.width = "7px";
    style.setProperty("width", "12");
    const width = style.width;
    style.cssText = "height: 13; left: 5px";
    return [doc.compatMode, width, style.height || "unset", style.left].join(" ");
  }
  return [document.compatMode, read("<div></div>"), read("<!doctype html><div></div>")].join(" / ");
})()
