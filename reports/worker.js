// Takes reports about problems that users of Sanderling send by pressing a button, and keeps them for
// 90 days. Nobody can read them from outside. README.md has the whole story.

import { DurableObject } from "cloudflare:workers";
import { dayOf, read, subjectOf } from "./report.js";

/** In bytes. The longest report, in letters that take four of them. */
const LONGEST = 32 * 1024;
const DAY = 24 * 3600 * 1000;
const KEPT_DAYS = 90;
/** Of one day. More would be made up, and fill the free room. */
const MOST = 10_000;

/** There is one of these. */
export class Reports extends DurableObject {
  constructor(state, env) {
    super(state, env);
    this.sql = state.storage.sql;
    this.sql.exec(`CREATE TABLE IF NOT EXISTS reports
      (id INTEGER PRIMARY KEY, day TEXT NOT NULL, kind TEXT NOT NULL, subject TEXT NOT NULL, report TEXT NOT NULL)`);
    this.sql.exec("CREATE INDEX IF NOT EXISTS by_day ON reports (day)");
  }

  /** Returns whether there was room. */
  async keep(report) {
    const now = Date.now();
    const { count } = this.sql.exec("SELECT COUNT(*) AS count FROM reports WHERE day = ?", dayOf(now)).one();
    if (count >= MOST) return false;
    // The day and no time, so that it cannot be matched with anything else.
    this.sql.exec(
      "INSERT INTO reports (day, kind, subject, report) VALUES (?, ?, ?, ?)",
      dayOf(now), report.kind, subjectOf(report), JSON.stringify(report));
    if (await this.ctx.storage.getAlarm() === null) await this.ctx.storage.setAlarm(now + DAY);
    return true;
  }

  /** Comes once a day while there are reports. */
  async alarm() {
    const now = Date.now();
    this.sql.exec("DELETE FROM reports WHERE day <= ?", dayOf(now - KEPT_DAYS * DAY));
    const { count } = this.sql.exec("SELECT COUNT(*) AS count FROM reports").one();
    if (count > 0) await this.ctx.storage.setAlarm(now + DAY);
  }
}

const answer = (status, text) => new Response(text, { status });

async function take(request, env) {
  // Pages in other browsers cannot send this without asking first, and get no permission.
  if (request.headers.get("content-type") !== "application/json") return answer(415, "not a report\n");
  if (Number(request.headers.get("content-length")) > LONGEST) return answer(413, "too long\n");
  // Against floods. Cloudflare counts this in memory for a minute, and it is written nowhere.
  const from = request.headers.get("cf-connecting-ip") ?? "";
  const { success } = await env.LIMIT.limit({ key: from });
  if (!success) return answer(429, "too many reports\n");
  const text = await request.text();
  const report = text.length <= LONGEST ? read(text) : null;
  if (!report) return answer(400, "not a report\n");
  const isKept = await env.REPORTS.getByName("all").keep(report);
  return isKept ? new Response(null, { status: 204 }) : answer(503, "too many reports today\n");
}

export default {
  async fetch(request, env) {
    const { pathname } = new URL(request.url);
    if (pathname === "/v1/report" && request.method === "POST") return take(request, env);
    return answer(404, "nothing here\n");
  },
};
