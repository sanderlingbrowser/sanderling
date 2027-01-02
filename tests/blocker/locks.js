// A page that never lets go of its lock.
navigator.locks.request("a", () => {
  chrome.runtime.sendMessage({ api: "held" });
  return new Promise(() => {});
});
