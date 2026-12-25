// Lets the test's page ask for anything that the background page can do.
addEventListener("ask", async ({ detail }) => {
  const answer = await chrome.runtime.sendMessage(JSON.parse(detail)).catch((error) => `threw ${error}`);
  document.documentElement.dataset.answer = JSON.stringify(answer ?? null);
});
globalThis.inWorld = "yes";
// The page's own scripts run with the page's things, whoever adds them.
addEventListener("DOMContentLoaded", () => {
  const added = document.createElement("script");
  added.textContent = "var ownScript = `${typeof pageValue} ${typeof inWorld}`;";
  document.documentElement.append(added);
});
