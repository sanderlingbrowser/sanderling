addEventListener("message", ({ data, source }) => {
  source.postMessage({ list: data, api: typeof globalThis.chrome?.runtime }, "*");
});
