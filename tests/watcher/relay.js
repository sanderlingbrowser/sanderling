// Gives the test's page what the background page has seen since the last time.
addEventListener("take-log", async ({ detail }) => {
  document.documentElement.dataset.log = JSON.stringify(await chrome.runtime.sendMessage(detail ?? "take"));
});
