const wanted = { permissions: ["bookmarks"], origins: ["https://a.example/*"] };
const asks = {
  async write(tab, text = tab.url) {
    const [{ result }] = await chrome.scripting.executeScript({
      target: { tabId: tab.id },
      func: (text) => (document.documentElement.dataset.clicked = text),
      args: [text],
    });
    return result;
  },
  async capture(tab) {
    const picture = await chrome.tabs.captureVisibleTab({ format: "png" });
    await asks.write(tab, picture.slice(0, 30));
  },
  async ask(tab) {
    const before = [await chrome.permissions.contains(wanted), typeof chrome.bookmarks];
    const answer = await chrome.permissions.request(wanted);
    const { origins } = await chrome.permissions.getAll();
    const tree = await chrome.bookmarks?.getTree();
    await asks.write(tab, JSON.stringify([...before, answer, origins, tree?.length ?? 0]));
  },
  async remove(tab) {
    const wrong = await chrome.permissions.remove({ permissions: ["scripting"] }).catch((error) => error.message);
    await asks.write(tab, JSON.stringify([wrong, await chrome.permissions.remove(wanted), await chrome.permissions.contains(wanted)]));
  },
};
chrome.action.onClicked.addListener((tab) => {
  const [, name] = /\?(\w+)$/.exec(tab.url) ?? [];
  asks[name](tab).catch((error) => console.error(`failed: ${error}`));
});
