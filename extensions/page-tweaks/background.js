// Counts visits. Sanderling closes this script when it has had nothing to do for 30 seconds.
const count = async (site) => {
  const { visits = {} } = await chrome.storage.local.get("visits");
  visits[site] = (visits[site] ?? 0) + 1;
  await chrome.storage.local.set({ visits });
  return visits[site];
};

chrome.runtime.onMessage.addListener((message, sender, reply) => {
  count(message.visited).then(reply);
  return true;
});
