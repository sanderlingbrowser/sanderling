// Runs in frames without an address of their own. The page hears of it, even from a sandbox.
if (parent !== self) {
  document.documentElement.dataset.about = `${document.readyState} ${getComputedStyle(document.documentElement).width}`;
  parent.postMessage(`about ${name}`, "*");
  chrome.runtime.sendMessage({ type: "sender" }).then(({ url, origin }) => {
    document.documentElement.dataset.sender = `${url} ${origin === location.ancestorOrigins[0]}`;
  });
}
