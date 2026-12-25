// A page that never lets go of its lock.
navigator.locks.request("a", () => {
  parent.postMessage("held", "*");
  return new Promise(() => {});
});
