const problems = [];

// What the page is doing. If it stops there, the title says so.
function at(step) {
  document.title = `popular: stopped at ${step}`;
}

// The server holds this back until the page asks for "/finished". The browser takes the title some
// time after the load event, however long the steps below take.
new Image().src = "/held.png";

function check(what, condition) {
  if (!condition) problems.push(what);
}

// Whether an element is as wide as a text, which is how a script can see generated content.
function reads(element, text) {
  const other = document.createElement("span");
  other.style.whiteSpace = "pre";
  other.textContent = text;
  document.body.append(other);
  const expected = other.getBoundingClientRect().width;
  other.remove();
  const width = element.getBoundingClientRect().width;
  if (Math.abs(width - expected) < 0.5) return true;
  problems.push(`${width.toFixed(1)} wide, "${text}" ${expected.toFixed(1)}`);
  return false;
}

function numbers() {
  const list = (id, ...texts) => {
    const items = document.getElementById(id).children;
    texts.forEach((text, index) => check(`${id} ${index}`, reads(items[index], text + ". x")));
  };
  list("plain", "1", "2", "3");
  list("from", "98", "1000", "1001");
  list("down", "3", "2", "1");
  list("greek", "α", "β");
  list("roman", "LXXXVIII", "LXXXIX");

  const lines = document.querySelectorAll(".line");
  check("line 10", reads(lines[0], "10"));
  check("line 11", reads(lines[1], "11"));
  const sections = document.querySelectorAll(".chapter p");
  check("section", reads(sections[3], "4/IV"));
  check("quotes", reads(document.getElementById("quote"), "aaaaxccccccxddb"));

  // Numbers follow changes that are before them.
  const first = document.createElement("li");
  first.textContent = "x";
  for (let count = 0; count < 9; count++) document.getElementById("plain").prepend(first.cloneNode(true));
  list("plain", "1", "2", "3", "4", "5", "6", "7", "8", "9", "10", "11", "12");
  document.querySelector(".line").remove();
  check("line after a change", reads(document.querySelector(".line"), "10"));
}

function words() {
  const long = document.getElementById("long");
  check(`long word ${long.scrollWidth}`, long.scrollWidth === 100 && long.offsetHeight > 60);
  const any = document.getElementById("any");
  check(`any place ${any.offsetWidth}`, any.offsetWidth < 25 && any.offsetHeight > 60);
  const missing = document.getElementById("missing").offsetWidth;
  check(`missing picture ${missing}`, missing > 50);
}

const frame = () => new Promise(requestAnimationFrame);

// Machines that draw in software are slow, but not that slow.
async function frames() {
  const start = performance.now();
  for (let count = 0; count < 10; count++) await frame();
  const time = Math.round(performance.now() - start);
  check(`10 frames in ${time} ms`, time < 5000);
}

async function animations() {
  const box = document.getElementById("box");
  const opacity = () => Number(getComputedStyle(box).opacity);

  // It goes from one keyframe to the next, tells when it is over, and leaves nothing behind.
  let told = 0;
  let animation = box.animate([{ opacity: 0 }, { opacity: 0.5 }], { duration: 1000, id: "fade" });
  animation.onfinish = (event) => {
    if (event instanceof AnimationPlaybackEvent) told++;
  };
  check("id", animation.id === "fade");
  check("listed", box.getAnimations().length === 1 && document.getAnimations()[0] === animation);
  check("state", animation.playState === "running");
  at("the start of an animation");
  await animation.ready;
  while (opacity() === 0 && animation.playState === "running") await frame();
  check(`half way ${opacity()}`, opacity() > 0 && opacity() < 0.5);
  at("the end of an animation");
  check("finished", (await animation.finished) === animation);
  await frame();
  check(`told ${told}`, told === 1);
  check(`over ${opacity()}`, opacity() === 1 && animation.playState === "finished");
  check("not listed", box.getAnimations().length === 0);

  at("an animation that keeps its end");
  // With `fill`, the end stays until it is cancelled.
  animation = box.animate({ opacity: [1, 0.25] }, { duration: 50, fill: "forwards", easing: "ease" });
  await animation.finished;
  await frame();
  check(`kept ${opacity()}`, opacity() === 0.25);
  animation.cancel();
  check(`cancelled ${opacity()}`, opacity() === 1 && animation.playState === "idle");

  at("a paused animation");
  // A paused one stands where a script puts it.
  animation = box.animate({ width: ["100px", "200px"] }, 1000);
  animation.pause();
  animation.currentTime = 250;
  await frame();
  check(`put ${box.offsetWidth}`, box.offsetWidth === 125);
  animation.finish();
  await frame();
  check(`width ${box.offsetWidth}`, box.offsetWidth === 100);

  at("an animation without a first keyframe");
  // Without the first or last keyframe, the element's own style takes that place.
  animation = box.animate({ width: "300px" }, 1000);
  animation.pause();
  animation.currentTime = 500;
  await frame();
  check(`from its style ${box.offsetWidth}`, box.offsetWidth === 200);
  animation.cancel();

  const timing = new KeyframeEffect(box, [], { duration: 100, iterations: 3, delay: 10 });
  check("timing", timing.getComputedTiming().endTime.toFixed(3) === "310.000");
  let refused = false;
  try {
    box.animate([{ opacity: 1, offset: 2 }], 100);
  } catch (error) {
    refused = error instanceof TypeError;
  }
  check("bad offset", refused);
}

function table() {
  const cell = document.getElementById("table").rows[0].cells[1];
  const middle = () => {
    const [outer, inner] = [cell, cell.firstElementChild].map((it) => it.getBoundingClientRect());
    return Math.abs(outer.top + outer.height / 2 - inner.top - inner.height / 2) < 1;
  };
  check("middle of a cell", middle());
  cell.append(document.createElement("div"));
  check("middle of a cell that changed", middle());
}

async function run() {
  try {
    at("the missing picture");
    const missing = document.getElementById("missing");
    if (!missing.complete) await new Promise((resolve) => (missing.onerror = resolve));
    check("nonce of a link", getComputedStyle(document.body).marginTop === "7px");
    at("numbers");
    numbers();
    at("words");
    words();
    at("a table");
    table();
    at("frames");
    await frames();
    await animations();
  } catch (error) {
    problems.push(String(error));
  }
  document.title = problems.length ? `popular: ${problems.slice(0, 6).join("; ")}` : "popular ready";
  await fetch("/finished");
}

run();
