// Darkens the page while that is switched on, and shows how often the user has been on this site.
const style = document.createElement("style");
style.textContent = `
  html, body { background: #16181d !important; color: #e4e6eb !important; }
  a { color: #8ab4f8 !important; }`;

const show = (dark) => {
  if (dark) document.documentElement.append(style);
  else style.remove();
};
chrome.storage.local.get({ dark: true }).then(({ dark }) => show(dark));
chrome.storage.onChanged.addListener(({ dark }) => {
  if (dark) show(dark.newValue);
});

addEventListener("DOMContentLoaded", async () => {
  const site = location.host || "local files";
  const visits = await chrome.runtime.sendMessage({ visited: site });
  const badge = document.createElement("div");
  badge.textContent = `Visit ${visits} to ${site}`;
  badge.style.cssText =
    "position: fixed; right: 12px; bottom: 12px; padding: 6px 10px; border-radius: 6px; " +
    "background: #2b6cb0; color: white; font: 13px sans-serif; z-index: 2147483647";
  document.body.append(badge);
});
