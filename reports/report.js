// What a report about a problem may say. The browser's side is src/report_page/mod.rs.

const KINDS = ["site", "crash", "other"];
const VERSION = /^\d{1,3}\.\d{1,3}\.\d{1,3}(-(preview|beta|rc)\.\d{1,3})?$/;
const NEEDED = ["kind", "text", "version"];
const isText = (longest) => (value) => typeof value === "string" && value !== "" && [...value].length <= longest;
const OTHERS = {
  page: isText(1000),
  ad_blocking: (value) => typeof value === "boolean",
  system: isText(120),
  errors: (value) => Array.isArray(value) && value.length > 0 && value.length <= 3 && value.every(isText(300)),
};

/** The report in this text, or null if it says anything else than it should, or more. */
export function read(text) {
  let report;
  try {
    report = JSON.parse(text);
  } catch {
    return null;
  }
  if (report === null || typeof report !== "object" || Array.isArray(report)) return null;
  const isRight =
    NEEDED.every((key) => Object.hasOwn(report, key)) &&
    KINDS.includes(report.kind) &&
    (report.text === "" || isText(4000)(report.text)) &&
    typeof report.version === "string" && VERSION.test(report.version) &&
    Object.entries(report).every(([key, value]) =>
      NEEDED.includes(key) || Object.hasOwn(OTHERS, key) && OTHERS[key](value));
  return isRight ? report : null;
}

/** What many reports about the same thing have in common: the site, or the place in our code. */
export function subjectOf(report) {
  if (report.kind === "crash") return /\bat (\S+:\d+):\d+:/.exec(report.errors?.[0] ?? "")?.[1] ?? "";
  try {
    return new URL(report.page).hostname.replace(/^www\./, "");
  } catch {
    return "";
  }
}

/** The day in UTC, such as "2027-01-01". */
export function dayOf(time) {
  return new Date(time).toISOString().slice(0, 10);
}
