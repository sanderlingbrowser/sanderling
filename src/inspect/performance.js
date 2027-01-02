// Recordings of what the thread of the page does, and of its scripts. The browser's side,
// `performance.rs`, checks and shapes what comes from here.
{
  const record = globalThis.__sanderlingRecord;

  /** How long a page still goes on after it has loaded, for a recording of its loading. */
  const AFTER_LOAD = 1000;
  const LONGEST_LOAD = 60000;

  const begin = (what) => {
    if (record(what) === undefined) throw new Error("This page is recorded already");
  };

  const end = (what) => {
    const recording = record(what);
    if (recording === undefined) {
      throw new Error("There is no recording. The page may have moved to another process.");
    }
    return { recording };
  };

  const loaded = () =>
    new Promise((done) => {
      const wait = () => setTimeout(done, AFTER_LOAD);
      if (document.readyState === "complete") return wait();
      addEventListener("load", wait, { once: true });
      setTimeout(done, LONGEST_LOAD);
    });

  const nothing = () => {};
  methods["Profiler.enable"] = nothing;
  methods["Profiler.disable"] = nothing;
  methods["Profiler.start"] = () => begin("profile");
  methods["Profiler.stop"] = () => end("stopProfile");
  /** With `anew`, ends a recording that somebody has left behind. */
  methods["Timeline.start"] = (params) => {
    if (params.anew) record("cancel");
    begin("start");
  };
  /** With `afterLoad`, only once the page has loaded and a little later. */
  methods["Timeline.stop"] = async (params) => {
    if (params.afterLoad) await loaded();
    return end("stop");
  };
  methods["Performance.enable"] = nothing;
  methods["Performance.disable"] = nothing;

  methods["Performance.getMetrics"] = () => {
    const { timing, timeOrigin } = performance;
    // Seconds, as in Chrome.
    const since = (time) => (time ? (time - timeOrigin) / 1000 : 0);
    const paint = performance.getEntriesByName("first-contentful-paint")[0];
    const values = {
      Timestamp: performance.now() / 1000,
      Documents: 1,
      Frames: 1 + document.querySelectorAll("iframe, frame").length,
      Nodes: document.evaluate("count(//node())", document, null, 1).numberValue,
      JSHeapUsedSize: Number(record("memory")),
      NavigationStart: since(timing.navigationStart),
      FirstContentfulPaint: paint ? paint.startTime / 1000 : 0,
      DomContentLoaded: since(timing.domContentLoadedEventEnd),
      LoadEventEnd: since(timing.loadEventEnd),
    };
    return { metrics: Object.entries(values).map(([name, value]) => ({ name, value })) };
  };

  stoppers.push(() => record("cancel"));
}
