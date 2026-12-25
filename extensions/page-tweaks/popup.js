const button = document.getElementById("switch");

const show = async () => {
  const { dark, visits } = await chrome.storage.local.get({ dark: true, visits: {} });
  button.textContent = dark ? "Turn dark pages off" : "Turn dark pages on";
  const total = Object.values(visits).reduce((sum, count) => sum + count, 0);
  document.getElementById("visits").textContent =
    `Visits: ${total}, sites: ${Object.keys(visits).length}`;
  return dark;
};

button.addEventListener("click", async () => {
  await chrome.storage.local.set({ dark: !(await show()) });
  await show();
});
show();
