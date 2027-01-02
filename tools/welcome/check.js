// Checks what the page itself understands, after train.py: node tools/welcome/check.js
"use strict";
const fs = require("fs");
const path = require("path");
const read = (name) => fs.readFileSync(path.join(__dirname, "../../src/welcome", name), "utf8");
const page = read("page.js").replace("enqueue(show);", "").replace("window.refresh", "globalThis.refresh");
const { understand } = new Function(`${read("model.js")}\n${page}\nreturn { understand };`)();

for (const file of fs.readdirSync(__dirname).filter((name) => name.endsWith(".txt")).sort()) {
  let right = 0;
  const lines = fs.readFileSync(path.join(__dirname, file), "utf8").split("\n").filter((line) => line.includes("=>"));
  for (const line of lines) {
    const [text, wanted] = line.split("=>");
    const found = understand(text);
    right += Object.keys(found).sort().join() === wanted.trim().split(/\s+/).filter(Boolean).sort().join();
    if (process.argv.includes("-v")) console.log(text, found);
  }
  console.log(`${file}: ${right} of ${lines.length}`);
}
