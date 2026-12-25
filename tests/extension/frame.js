// Runs in a frame of a web page.
chrome.runtime.sendMessage({ type: "sender" }).then(({ frameId, tab }) => {
  document.documentElement.dataset.sender = JSON.stringify([frameId > 0, tab.url !== location.href]);
});
