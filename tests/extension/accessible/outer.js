// Passes a content script's message on to a sandboxed page, and that page's answer back.
let port;
addEventListener("message", ({ data, ports, source, origin }) => {
  if (source !== parent) {
    port.postMessage({ ...data, from: origin });
    return;
  }
  [port] = ports;
  const frame = document.createElement("iframe");
  frame.src = "../sandboxed.html";
  frame.onload = () => frame.contentWindow.postMessage(data.itself.list, "*");
  document.body.append(frame);
});
