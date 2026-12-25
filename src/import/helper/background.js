// Sanderling fills this in. It is a port on this computer, with a secret that is made anew each
// time, and nothing answers there once the import is over.
const SANDERLING = "ADDRESS";

async function handOver() {
  try {
    // Only those of normal windows, not of private ones.
    const cookies = await chrome.cookies.getAll({});
    const answer = await fetch(SANDERLING, { method: "POST", body: JSON.stringify(cookies) });
    if (!answer.ok) throw new Error(`Sanderling answered ${answer.status}`);
  } catch (error) {
    console.error(error);
    await chrome.action.setBadgeText({ text: "!" });
    await chrome.action.setTitle({
      title: "Could not reach Sanderling. Open the import there, then click here to try again.",
    });
    return;
  }
  await chrome.management.uninstallSelf();
}

chrome.runtime.onInstalled.addListener(handOver);
chrome.action.onClicked.addListener(handOver);
