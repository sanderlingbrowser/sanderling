// node --test reports/report.test.js

import assert from "node:assert/strict";
import { test } from "node:test";
import { dayOf, read, subjectOf } from "./report.js";

const small = { kind: "site", text: "a", version: "0.1.0-preview.31" };
const all = {
  ...small, page: "https://www.a.test/b", ad_blocking: true, system: "Ubuntu 24.04 (x86_64)",
  errors: ["2027-01-01 00:00:00 UTC, Sanderling 0.1.0 on linux, a page crashed: at src/a.rs:12:3: b"],
};
const reads = (report) => read(JSON.stringify(report)) !== null;

test("takes only what a report may say", () => {
  assert.ok(reads(small) && reads(all));
  assert.ok(reads({ ...small, text: "" }) && reads({ ...small, text: "🐦".repeat(4000) }));
  for (const wrong of [
    { id: "3f2a" }, { kind: "spam" }, { kind: undefined }, { text: 1 }, { text: "a".repeat(4001) }, { version: "x" },
    { page: "" }, { page: "a".repeat(1001) }, { ad_blocking: "on" }, { system: "a".repeat(121) }, { errors: "a" },
    { errors: [] }, { errors: ["a", "a", "a", "a"] }, { errors: [1] }, { errors: ["a".repeat(301)] }, { toString: "a" },
  ]) assert.ok(!reads({ ...all, ...wrong }), JSON.stringify(wrong));
  for (const text of ["", "null", "[]", "1", "{", "{}"]) assert.equal(read(text), null);
});

test("finds what reports have in common", () => {
  assert.equal(subjectOf(all), "a.test");
  assert.equal(subjectOf({ ...all, kind: "crash" }), "src/a.rs:12");
  assert.equal(subjectOf({ ...all, kind: "crash", errors: undefined }), "");
  assert.equal(subjectOf(small), "");
  assert.equal(subjectOf({ ...small, page: "no address" }), "");
});

test("days are those of UTC", () => {
  assert.equal(dayOf(Date.UTC(2027, 0, 1, 23, 59, 59)), "2027-01-01");
});
