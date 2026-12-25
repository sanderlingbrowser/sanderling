chrome.runtime.onMessage.addListener(({ type }) => {
  if (type === "offscreen") return Promise.resolve([top === self, typeof chrome.runtime.id]);
});
