"use strict";

// Each part is built once from what is set, and again when that has changed. What the user is
// typing stays, because fields are kept by name.

const PARTS = [
  ["", "General", general],
  ["profiles", "Profiles", profiles],
  ["appearance", "Appearance", appearance],
  ["privacy", "Privacy and security", privacy],
  ["sites", "Site permissions", sitePermissions],
  ["downloads", "Downloads", downloads],
  ["extensions", "Extensions", extensions],
  ["ai", "AI", ai],
  ["performance", "Performance", performance],
  ["updates", "Updates", updates],
];

let state = null;
/** What sites keep. Null until it has been asked for. */
let sites = null;
let extensionList = [];
/** The extensions of other browsers. */
let moves = { is_looking: true, profiles: [] };
let filter = "";
/** What is chosen for a site that is being typed. */
const adding = { how: "allow", kind: "location" };
/** The button whose question is open. */
let asking = null;
/** The profile whose looks are open, by its ID. */
let editing = null;
/** What is chosen for a new profile, and for the one that is open. */
let looks = { new: null, open: null };

// Asking the browser

async function send(wish) {
  const answer = await fetch("/_ask?" + encodeURIComponent(JSON.stringify(wish)));
  const content = await answer.json();
  if (content?.error) throw new Error(content.error);
  return content;
}

let problemTimer = 0;
function tell(text) {
  const problem = document.getElementById("problem");
  problem.textContent = text;
  problem.hidden = false;
  clearTimeout(problemTimer);
  problemTimer = setTimeout(() => (problem.hidden = true), 8000);
}

/** Returns whether it worked. */
async function wish(what) {
  try {
    state = await send(what);
    if (what !== "get") document.getElementById("problem").hidden = true;
    return true;
  } catch (error) {
    tell(error.message);
    return false;
  } finally {
    show();
  }
}

const set = (name, value) => wish({ set: { [name]: value } });

window.refresh = async () => {
  try {
    [extensionList, moves] = await Promise.all([send("extensions"), send("extension_moves")]);
  } catch (error) {
    tell(error.message);
  }
  await wish("get");
};

async function loadSites() {
  try {
    sites = await send("sites");
  } catch (error) {
    sites = [];
    tell(error.message);
  }
  show();
}

// Building

function make(tag, properties = {}, ...children) {
  const element = document.createElement(tag);
  for (const [name, value] of Object.entries(properties)) {
    if (name in element) element[name] = value;
    else element.setAttribute(name, value);
  }
  element.append(...children.filter((child) => child != null));
  return element;
}

function row(title, note, ...controls) {
  const words = make("div", { className: "words" }, make("div", {}, title));
  for (const line of [note || []].flat()) words.append(make("div", { className: "note" }, line));
  return make("div", { className: "row" }, words, ...controls);
}

const card = (...rows) => make("div", { className: "card" }, ...rows);
const space = () => make("div", { className: "space" });
const heading = (text) => make("h3", {}, text);

function button(name, label, act, kind = "") {
  return make("button", { type: "button", "data-name": name, className: kind, onclick: act }, label);
}

function toggle(name, title, note) {
  const isOn = state[name];
  const control = button(name, "", () => set(name, !isOn), "switch");
  control.setAttribute("role", "switch");
  control.setAttribute("aria-checked", isOn);
  control.setAttribute("aria-label", title);
  return row(title, note, control);
}

/** `options` are pairs of a label and a value. */
function choice(name, title, note, options) {
  const now = options.findIndex(([, value]) => value === state[name]);
  const select = make("select", { "data-name": name, "aria-label": title });
  select.append(...options.map(([label], index) => make("option", { value: index }, label)));
  select.selectedIndex = now;
  select.onchange = () => set(name, options[select.selectedIndex][1]);
  return row(title, note, select);
}

/** Numbers that are not among the options come from the settings file or another browser. */
function withNow(name, options, label) {
  const now = state[name];
  if (options.some(([, value]) => Math.abs(value - now) < 0.001)) {
    return options.map(([text, value]) => [text, Math.abs(value - now) < 0.001 ? now : value]);
  }
  return [...options, [label(now), now]].sort((a, b) => a[1] - b[1]);
}

/** A button that asks before it does something that cannot be undone. */
function risky(name, title, note, label, question, act) {
  if (asking !== name) {
    const open = () => {
      asking = name;
      show();
      document.querySelector(`[data-name="${CSS.escape(name)} no"]`)?.focus();
    };
    return row(title, note, button(name, label, open));
  }
  const close = (then) => async () => {
    asking = null;
    if (then) await then();
    show();
  };
  return row(
    title,
    question,
    button(name + " yes", label, close(act), "danger"),
    button(name + " no", "Cancel", close()),
  );
}

function list(name, title, note, placeholder) {
  const rows = state[name].map((entry) =>
    row(entry, null, button(`${name} ${entry}`, "Remove", () => wish({ remove: [name, entry] }))),
  );
  const input = make("input", {
    "data-name": name,
    "aria-label": title,
    placeholder,
    spellcheck: false,
  });
  const form = make("form", {}, input, make("button", {}, "Add"));
  form.onsubmit = async (event) => {
    event.preventDefault();
    const typed = input.value.trim();
    if (!typed) return;
    if (await wish({ add: [name, typed] })) field(name).value = "";
  };
  return card(row(title, note), ...rows, make("div", { className: "row" }, form));
}

const field = (name) => document.querySelector(`input[data-name="${CSS.escape(name)}"]`);

// The parts

/** Systems that cannot be asked have none of this. */
function defaultBrowser() {
  const now = state.default_browser;
  if (!now) return [];
  if (now === "yes") return [card(row("Sanderling is your default browser", "Links from other programs open here.")), space()];
  const isInstalled = now !== "not_installed";
  const note = isInstalled
    ? "Links from other programs then open here."
    : "Only an installed Sanderling can be that. Get the installer from sanderlingbrowser.com.";
  const make = isInstalled ? button("default browser", "Make default", () => wish("become_default_browser"), "main") : null;
  return [card(row("Default browser", note, make)), space()];
}

function general() {
  const engines = state.engines.map(({ name, address }) => [name, address]);
  if (engines.every(([, address]) => address !== state.search)) {
    engines.push(["Imported search engine", state.search]);
  }
  return [
    ...defaultBrowser(),
    card(choice("search", "Search engine", "For words typed in the address bar.", engines)),
    heading("When Sanderling starts"),
    card(
      toggle("reopen_tabs", "Open the tabs of last time again"),
      ...(state.reopen_tabs
        ? [toggle("start_asleep", "Leave all of them asleep", "Each loads once you choose it. Sanderling starts with a new tab.")]
        : []),
    ),
    space(),
    list(
      "start_pages",
      "Pages that open at the start",
      state.start_pages.length ? null : "None. Sanderling starts with a new tab.",
      "example.com",
    ),
    heading("Another browser"),
    card(
      row(
        "Import from Brave or Chrome",
        "Bookmarks, history, sign-ins and settings.",
        make("button", { disabled: !state.can_import, onclick: () => wish("import") }, "Import…"),
      ),
      row(
        "Extensions from Brave or Chrome",
        "With their settings and everything they have saved.",
        make("button", { disabled: !state.can_import, onclick: () => go("/extensions") }, "Choose…"),
      ),
    ),
  ];
}

const SVG = "http://www.w3.org/2000/svg";

/** The circle of a profile: a picture, or the first letter of the name. */
function avatar({ name, color, picture, image }, className = "avatar") {
  const circle = make("span", { className, "aria-hidden": true });
  const { colors, pictures } = state.profiles;
  circle.style.background = (colors.find((one) => one.name === color) ?? colors[0]).value;
  const known = pictures.find((one) => one.name === picture);
  if (picture === "own" && image) {
    circle.append(make("img", { src: `data:image/png;base64,${image}`, alt: "" }));
  } else if (known) {
    const svg = document.createElementNS(SVG, "svg");
    svg.setAttribute("viewBox", "0 0 24 24");
    const path = document.createElementNS(SVG, "path");
    path.setAttribute("d", known.outline);
    path.setAttribute("fill", "#ffffff");
    svg.append(path);
    circle.append(svg);
  } else {
    circle.append(([...name.trim()][0] ?? "?").toUpperCase());
  }
  return circle;
}

/** How wide and high a picture of a profile's own is. */
const IMAGE_SIZE = 256;

/** Makes a small square PNG, in base64, from the middle of a picture in a file. */
async function ownPicture(file) {
  const address = await new Promise((done, fail) => {
    const reader = new FileReader();
    reader.onload = () => done(reader.result);
    reader.onerror = fail;
    reader.readAsDataURL(file);
  });
  const image = new Image();
  await new Promise((done, fail) => {
    image.onload = done;
    image.onerror = fail;
    image.src = address;
  });
  const [width, height] = [image.naturalWidth, image.naturalHeight];
  const side = Math.min(width, height);
  const canvas = make("canvas", { width: IMAGE_SIZE, height: IMAGE_SIZE });
  const context = canvas.getContext("2d");
  context.imageSmoothingQuality = "high";
  context.drawImage(image, (width - side) / 2, (height - side) / 2, side, side, 0, 0, IMAGE_SIZE, IMAGE_SIZE);
  return canvas.toDataURL("image/png").split(",")[1];
}

// Avatars that the user describes

/** What the browser says about them. Null until it has been asked. */
let avatars = null;
/** The pictures of each, by its number. */
const drawn = new Map();
/** What is to be made once the download is complete. */
let waiting = null;
let isAsking = false;
/** What the user is describing. Kept here, as the part is built anew when something else changes. */
let described = "";
/** Whether the question about the download is open. */
let isAskingToDownload = false;
/** Why the last words can't be drawn, and what could be instead. */
let refusal = null;
/** The forms that show them, and how each draws them anew. */
const describers = new Map();

/** A picture that moves, unless the user has asked for calm. */
function moving(id, className) {
  const canvas = make("canvas", { className, width: 128, height: 128, "aria-hidden": true });
  canvas.dataset.avatar = id;
  paint(canvas, 0);
  return canvas;
}

function paint(canvas, frame) {
  const pictures = drawn.get(canvas.dataset.avatar);
  if (!pictures?.sheet) return;
  const { sheet, columns } = pictures;
  const side = sheet.naturalWidth / columns;
  const context = canvas.getContext("2d");
  context.clearRect(0, 0, 128, 128);
  const [x, y] = [(frame % columns) * side, Math.floor(frame / columns) * side];
  context.drawImage(sheet, x, y, side, side, 0, 0, 128, 128);
}

const calm = matchMedia("(prefers-reduced-motion: reduce)");
let isMoving = false;
/** One loop for all of them. It ends when none is left. */
function move() {
  if (isMoving) return;
  isMoving = true;
  let last = -1;
  const step = (time) => {
    const all = document.querySelectorAll("canvas[data-avatar]");
    isMoving = all.length > 0 && !calm.matches;
    if (!isMoving) return;
    const frame = Math.floor(time / 62.5) % 64;
    if (frame !== last) for (const canvas of all) paint(canvas, frame);
    last = frame;
    requestAnimationFrame(step);
  };
  requestAnimationFrame(step);
}

async function fetchDrawn(id) {
  const { still, sheet, columns } = await send({ avatar_picture: id });
  const image = new Image();
  await new Promise((done, fail) => {
    image.onload = done;
    image.onerror = fail;
    image.src = `data:image/png;base64,${sheet}`;
  });
  drawn.set(id, { still, sheet: image, columns });
}

/** Says something to the browser about avatars, and looks again until nothing is going on. */
async function askAboutAvatars(what) {
  refusal = null;
  try {
    const answer = await send(what);
    if (answer.refusal) refusal = answer.refusal;
    else avatars = answer;
    if (!refusal && what.describe_avatar && avatars.state !== "ready") {
      waiting = what.describe_avatar;
      isAskingToDownload = avatars.state === "missing";
    }
  } catch (error) {
    refusal = { text: error.message };
  }
  if (refusal) {
    for (const draw of describers.values()) draw();
    return;
  }
  await lookAtAvatars();
  if (isAsking) return;
  isAsking = true;
  while (describers.size && (avatars.state === "downloading" || avatars.left)) {
    await new Promise((done) => setTimeout(done, 300));
    try {
      avatars = await send("avatars");
      await lookAtAvatars();
    } catch (error) {
      tell(error.message);
      break;
    }
  }
  isAsking = false;
}

async function lookAtAvatars() {
  for (const id of avatars.all) if (!drawn.has(id)) await fetchDrawn(id).catch(() => drawn.set(id, {}));
  for (const [form, draw] of describers) form.isConnected ? draw() : describers.delete(form);
  move();
  if (avatars.state === "ready" && waiting) {
    const words = waiting;
    waiting = null;
    await askAboutAvatars({ describe_avatar: words });
  }
}

/** The field for the words and what has come of them. `choose` gets the number of one. */
function describer(key, look, choose) {
  const input = make("input", {
    "data-name": `avatar words ${key}`,
    "aria-label": "Describe your avatar",
    placeholder: "Your avatar: a fox astronaut, an old robot, anything you like",
    maxLength: 200,
    value: described,
  });
  input.oninput = () => {
    described = input.value;
    refusal = null;
    draw();
  };
  const order = () => {
    const words = described.trim();
    if (!words) return input.focus();
    askAboutAvatars({ describe_avatar: words });
  };
  input.onkeydown = (event) => {
    if (event.key !== "Enter" || event.isComposing) return;
    // Enter in the other fields saves the profile.
    event.preventDefault();
    order();
  };
  const start = button(`make avatar ${key}`, "Make 3", order);
  const below = make("div", { className: "made" });
  const tiles = make("div", { className: "tiles" });
  tiles.setAttribute("role", "radiogroup");
  tiles.setAttribute("aria-label", "Your avatars");
  const note = (text, role) => {
    const it = make("p", { className: "note" }, text);
    if (role) it.setAttribute("role", role);
    return it;
  };
  const bar = (value, label) => {
    const it = make("progress", { max: 1, value });
    it.setAttribute("aria-label", label);
    return it;
  };
  const stop = (what) => button(`stop avatars ${key}`, "Stop", () => {
    waiting = null;
    askAboutAvatars(what);
  });
  const offer = (idea) => idea && (() => button(`idea ${key}`, "Yes, draw that", () => {
    described = input.value = idea;
    input.focus();
    order();
  }));
  /** Who made the models. */
  const credits = () => {
    const it = make("p", { className: "note" });
    const by = (name, href) => make("a", { href, target: "_blank" }, name);
    it.append(
      "With thanks to the people whose open models do the work: ",
      by("MiniT2I", "https://github.com/PeppaKing8/minit2i-jax"), " by Xianbang Wang, Hanhong Zhao, Yiyang Lu, Kangyang Zhou, Linrui Ma and Kaiming He, in a ",
      by("compact version", "https://huggingface.co/lox9973/MiniT2I-B-16-MF-compact"), " by lox9973, draws the picture. ",
      by("TripoSR", "https://huggingface.co/stabilityai/TripoSR"), " by Stability AI and Tripo AI makes the figure.",
    );
    return it;
  };
  /** What is shown below the field: its name, the text, how far it is, and the rest. */
  const status = () => {
    if (refusal) return ["refusal", refusal.text, null, offer(refusal.idea)];
    if (!avatars) return [""];
    const { state, done, total, left, progress, trouble, idea } = avatars;
    if (state === "downloading") {
      return ["download", `Downloading, ${bytes(done)} of ${bytes(total)}`, done / total, () => stop("stop_avatar_download")];
    }
    if (state === "missing" && isAskingToDownload) {
      const no = button(`no avatars ${key}`, "Not now", () => {
        isAskingToDownload = false;
        waiting = null;
        draw();
      });
      const yes = button(`download avatars ${key}`, `Download ${bytes(total)}`, () => {
        isAskingToDownload = false;
        askAboutAvatars("download_avatars");
      }, "main");
      return [
        "question",
        `This needs one download of ${bytes(total)}. After that, your avatars are made on this computer, and your words are not sent anywhere.`,
        null,
        () => make("div", { className: "made" }, make("div", { className: "buttons" }, yes, no), credits()),
      ];
    }
    if (left) return ["making", `Making ${left} on this computer…`, progress, () => stop("stop_avatars")];
    return trouble ? ["trouble", trouble, null, offer(idea)] : [""];
  };
  let shown = "";
  /** Only the text and the bar change while the same goes on, so that a button stays under the mouse. */
  const drawStatus = () => {
    const [name, text, value, rest] = status();
    const now = name + (rest && value == null ? text : "");
    if (now !== shown) {
      shown = now;
      below.replaceChildren();
      if (name) below.append(note(text, name === "download" ? null : "status"));
      if (value != null) below.append(bar(value, text));
      if (rest) below.append(rest());
      return;
    }
    const [line, progress] = below.children;
    if (line && line.textContent !== text) line.textContent = text;
    if (value != null) progress.value = value;
  };
  const tile = (id, index) => {
    const it = button(`avatar ${id} ${key}`, moving(id, "figure"), () => choose(id), "tile");
    it.setAttribute("role", "radio");
    it.setAttribute("aria-label", `Avatar ${index + 1}`);
    it.dataset.id = id;
    return it;
  };
  const draw = () => {
    drawStatus();
    const isBusy = avatars?.left > 0 || avatars?.state === "downloading";
    const isSame = avatars?.all.length && described.trim() === avatars.wish;
    start.textContent = isSame ? "Make 3 more" : "Make 3";
    start.disabled = isBusy;
    // Only what is new comes in, so that the focus stays where it is.
    const ids = avatars?.all.filter((id) => drawn.get(id)?.sheet) ?? [];
    const old = new Map([...tiles.children].filter(({ dataset }) => dataset.id).map((it) => [it.dataset.id, it]));
    for (const it of tiles.querySelectorAll(".empty")) it.remove();
    for (const [id, it] of old) if (!ids.includes(id)) it.remove();
    [...ids].reverse().forEach((id, index) => old.has(id) || tiles.prepend(tile(id, index)));
    for (let i = 0; i < (avatars?.left ?? 0); i++) tiles.prepend(make("span", { className: "tile empty" }));
    for (const it of tiles.querySelectorAll("[data-id]")) {
      it.setAttribute("aria-checked", look.picture === "own" && look.avatar === it.dataset.id);
    }
    tiles.hidden = !tiles.children.length;
  };
  const whole = make(
    "div",
    { className: "describer" },
    make("div", { className: "wish" }, input, start),
    below,
    tiles,
  );
  describers.set(whole, draw);
  draw();
  if (!avatars) askAboutAvatars("avatars");
  // It is not on the page yet.
  else setTimeout(() => (move(), isAsking || askAboutAvatars("avatars")));
  return { whole, draw };
}

/** Name, color and picture. `id` is null for a new profile. */
function profileForm(id, look, submit, ...others) {
  const key = id ?? "new";
  const preview = make("div", { className: "preview" }, avatar(look, "avatar large"));
  const input = make("input", {
    "data-name": `profile name ${key}`,
    "aria-label": "Name",
    placeholder: "Name, such as Work",
    maxLength: 40,
    spellcheck: false,
    value: look.name,
  });
  const draw = () => {
    const circle = avatar(look, "avatar large");
    if (look.picture === "own" && drawn.get(look.avatar)?.sheet) circle.replaceChildren(moving(look.avatar, "figure"));
    preview.replaceChildren(circle);
    avatarField.draw();
    own.setAttribute("aria-pressed", look.picture === "own" && !look.avatar);
    for (const choice of form.querySelectorAll("[data-kind]")) {
      choice.setAttribute("aria-checked", look[choice.dataset.kind] === choice.dataset.value);
    }
  };
  input.oninput = () => {
    look.name = input.value;
    draw();
  };
  const pick = (kind, value, label, content) => {
    const it = button(`${kind} ${value} ${key}`, content, () => {
      look[kind] = value;
      draw();
    }, `pick ${kind}`);
    it.setAttribute("role", "radio");
    it.setAttribute("aria-label", label);
    it.title = label;
    it.dataset.kind = kind;
    it.dataset.value = value;
    return it;
  };
  const file = make("input", { type: "file", accept: "image/*", hidden: true });
  file.onchange = async () => {
    if (!file.files.length) return;
    try {
      look.image = await ownPicture(file.files[0]);
      look.isNewImage = true;
      look.avatar = null;
      look.picture = "own";
      draw();
    } catch {
      tell("This file is not a picture that can be shown here.");
    }
  };
  const own = button(`own ${key}`, "Choose a file…", () => file.click());
  const avatarField = describer(key, look, (number) => {
    look.image = drawn.get(number).still;
    look.isNewImage = true;
    look.picture = "own";
    look.avatar = number;
    draw();
    move();
  });
  const group = (label, ...all) => {
    const it = make("div", { className: "picks" }, ...all);
    it.setAttribute("role", "radiogroup");
    it.setAttribute("aria-label", label);
    return it;
  };
  const { colors } = state.profiles;
  const form = make(
    "form",
    { className: "profile" },
    preview,
    make(
      "div",
      { className: "looks" },
      input,
      avatarField.whole,
      group("Color", ...colors.map(({ name }) => pick("color", name, name, avatar({ name: " ", color: name }, "dot")))),
      group(
        "Picture",
        pick("picture", "", "First letter", "A"),
        own,
        file,
      ),
      make("div", { className: "buttons" }, make("button", { className: "main" }, submit), ...others),
    ),
  );
  form.onsubmit = async (event) => {
    event.preventDefault();
    const { name, color, picture, isNewImage } = look;
    const what = {
      name,
      color,
      picture,
      image: isNewImage ? look.image : null,
      avatar: isNewImage ? look.avatar ?? null : null,
    };
    const isDone = await wish(id === null ? { add_profile: what } : { change_profile: [id, what] });
    if (!isDone) return;
    if (id === null) {
      looks.new = null;
      // What is typed stays otherwise.
      field("profile name new").value = "";
    } else {
      editing = null;
    }
    show();
  };
  draw();
  return make("div", { className: "row" }, form);
}

function profiles() {
  const { all, colors } = state.profiles;
  const rows = all.flatMap((profile) => {
    const { id, name } = profile;
    if (editing === id) {
      const cancel = button(`cancel ${id}`, "Cancel", () => {
        editing = null;
        show();
      });
      return [profileForm(id, looks.open, "Save", cancel)];
    }
    const key = `delete profile ${id}`;
    const edit = button(`edit ${id}`, "Edit", () => {
      editing = id;
      looks.open = { ...profile };
      show();
      field(`profile name ${id}`)?.focus();
    });
    const open = button(`open ${id}`, "Open", () => wish({ open_profile: id }));
    const canDelete = !profile.is_current && !profile.is_first;
    const element = canDelete
      ? risky(
        key,
        name,
        null,
        "Delete",
        [
          `Delete ${name}? Its bookmarks, history, sign-ins, passkeys, extensions and settings are gone for good.`,
          ...(profile.has_passkeys
            ? ["Passkeys for some sites are kept only in this profile. Without them, you may not get into those accounts again."]
            : []),
        ],
        () => wish({ remove_profile: id }),
      )
      : row(name, profile.is_current ? "You are using this one" : "The first one. It cannot be deleted.");
    if (asking !== key) {
      element.querySelector(".words").after(edit, ...(profile.is_current ? [] : [open]));
    }
    element.prepend(avatar(profile));
    return [element];
  });
  if (!looks.new) {
    const used = new Set(all.map(({ color }) => color));
    const free = colors.find(({ name }) => !used.has(name)) ?? colors[all.length % colors.length];
    looks.new = { name: "", color: free.name, picture: "" };
  }
  return [
    card(
      row(
        "Each profile is a browser of its own",
        "With its own tabs, sign-ins, bookmarks, history, extensions and settings. Good for work and home, or for several people who share this computer.",
      ),
      ...rows,
    ),
    heading("Add a profile"),
    card(profileForm(null, looks.new, "Add and open")),
    make(
      "p",
      { className: "note below" },
      "Profiles keep things apart. They are no lock: whoever uses your account on this computer can open all of them.",
    ),
  ];
}

function nameField() {
  const input = make("input", {
    "data-name": "name",
    "aria-label": "Your name",
    maxlength: 40,
    value: state.name,
    placeholder: "None",
    spellcheck: false,
  });
  input.onchange = () => set("name", input.value);
  return row("Your name", "New tabs greet you with it. It stays on this computer, and sites do not see it. Empty it to remove it.", input);
}

function appearance() {
  const sizes = [50, 67, 75, 80, 90, 100, 110, 125, 150, 175, 200, 250, 300];
  const percent = (zoom) => `${Math.round(zoom * 100)}%`;
  const zooms = sizes.map((size) => [`${size}%`, size / 100]);
  const readingSpeeds = [0.75, 1, 1.25, 1.5, 1.75, 2].map((speed) => [`${speed}×`, speed]);
  const interfaceSizes = zooms.filter(([, size]) => size >= 0.75 && size <= 2);
  return [
    card(
      toggle(
        "mood",
        "Ask how I am in a new tab",
        "Your answer sets the colors and the shore for the day. It stays on this computer, is never saved, and sites do not see it.",
      ),
      nameField(),
      choice("appearance", "Light or dark", "Also tells sites which one you like.", [
        ["Same as the system", null],
        ["Light", "light"],
        ["Dark", "dark"],
      ]),
    ),
    heading("Size"),
    card(
      choice(
        "interface_size",
        "Tabs, address bar and menus",
        "The browser's own text and buttons, and these settings.",
        withNow("interface_size", interfaceSizes, percent),
      ),
      choice("zoom", "Websites", "Ctrl and + or - changes a single page.", withNow("zoom", zooms, percent)),
    ),
    heading("Spelling"),
    card(
      choice(
        "spelling",
        "Check spelling when I write",
        "Right-click a marked word to correct it. Words are checked on this computer and sent nowhere.",
        [
          ["In the system's language, if it is English", null],
          ["English (United States)", "american-english"],
          ["English (United Kingdom)", "british-english"],
          ["English (Canada)", "canadian-english"],
          ["English (Australia)", "australian-english"],
          ["Off", "off"],
        ],
      ),
    ),
    space(),
    list("own_words", "My words", "They are never marked.", "A word"),
    heading("Listen Mode"),
    card(
      choice(
        "reading_voice",
        "Voice",
        "For English text. It speaks on this computer, and what it reads is sent nowhere.",
        state.voices,
      ),
      choice(
        "reading_speed",
        "Speed",
        "",
        withNow("reading_speed", readingSpeeds, (speed) => `${speed}×`),
      ),
    ),
    heading("Window"),
    card(
      toggle("bookmarks_bar", "Bookmarks bar"),
      toggle("vertical_tabs", "Tabs at the side"),
      toggle(
        "companion",
        "Companion",
        "A small sanderling at the bottom of the window. It runs while a page loads and naps when you are away. Websites cannot see it.",
      ),
      toggle("tabs_in_order", "Ctrl+Tab goes through tabs in order", "Otherwise to the tab used last."),
      toggle("system_frame", "Title bar of the system", state.system_frame_waits ? "Counts from the next start." : undefined),
    ),
  ];
}

function bytes(count) {
  const units = ["bytes", "KB", "MB", "GB"];
  let unit = 0;
  while (count >= 1000 && unit < units.length - 1) {
    count /= 1000;
    unit += 1;
  }
  return `${count < 10 && unit ? count.toFixed(1) : Math.round(count)} ${units[unit]}`;
}

function describe(site) {
  const kept = [];
  if (site.cookies) kept.push(site.cookies === 1 ? "1 cookie" : `${site.cookies} cookies`);
  if (site.has_data) kept.push(site.bytes ? `${bytes(site.bytes)} of data` : "data");
  return kept.join(", ");
}

async function forget(site) {
  await wish({ forget: site });
  await loadSites();
}

/** More rows would be slow to build, and nobody reads them. */
const MOST_ROWS = 100;

function siteData() {
  if (!sites) {
    loadSites();
    return [card(row("Looking at what sites have kept…"))];
  }
  const count = sites.length === 1 ? "1 site has" : `${sites.length} sites have`;
  const all = risky(
    "forget all",
    `${count} stored something on this computer`,
    "Such as sign-ins, shopping carts and choices about cookies.",
    "Delete all",
    "Delete what all sites have stored? You will be signed out of most of them.",
    () => forget(null),
  );
  if (!sites.length) return [card(row("No site has stored anything"))];
  const input = make("input", {
    "data-name": "site filter",
    "aria-label": "Search sites",
    placeholder: "Search sites",
    spellcheck: false,
    value: filter,
  });
  const found = make("div");
  const fill = () => {
    const matching = sites.filter((site) => site.name.includes(filter.trim().toLowerCase()));
    const rows = matching
      .slice(0, MOST_ROWS)
      .map((site) =>
        row(site.name, describe(site), button(`forget ${site.name}`, "Delete", () => forget(site.name))),
      );
    const rest = matching.length - rows.length;
    if (rest > 0) rows.push(row(`${rest} more. Search to find them.`));
    if (!matching.length) rows.push(row("No such site."));
    found.replaceChildren(...rows);
  };
  input.oninput = () => {
    filter = input.value;
    fill();
  };
  fill();
  input.style.flex = "1";
  return [
    card(all),
    space(),
    card(make("div", { className: "row" }, input), found),
  ];
}

/** Null where the system keeps them. */
function passkeys() {
  if (!state.passkeys) return [];
  const rows = state.passkeys.map(({ id, site, name, made_at }) => {
    const day = new Date(made_at * 1000).toLocaleDateString();
    return risky(
      `passkey ${id}`,
      site,
      `${name}, made on ${day}`,
      "Remove",
      `Remove the passkey for ${site}? You can no longer sign in with it, and it can't be brought back.`,
      () => wish({ remove_passkey: id }),
    );
  });
  const none = row("No passkeys on this computer", "Sites can offer to make one when you sign in.");
  return [heading("Passkeys on this computer"), card(...(rows.length ? rows : [none]))];
}

/** Only copies that count their users have a switch for it. */
function usageReport() {
  if (state.usage_report === null) return [];
  const note = make("span");
  const link = make("a", { href: "https://sanderlingbrowser.com/stats", target: "_blank" }, "See the numbers");
  note.append("Once a day, Sanderling reports that it was used, with its version and your system. No ID, nothing about pages. ", link);
  return [toggle("usage_report", "Help count Sanderling users", note)];
}

/** Whether what is kept on the disk is encrypted, and against whom that helps. */
function sealing() {
  switch (state.sealing) {
    case "on":
      return [
        "Encrypted on this computer",
        "Cookies, site data, history, open tabs and what extensions store. Nobody can read a copy of the files on another computer. Programs that you run yourself could still get at them.",
      ];
    case "locked":
      return [
        "Your data is locked",
        "The system did not give out the key for it. Nothing is lost, and nothing is saved until you unlock your keyring and start Sanderling again.",
      ];
    case "later":
      return [
        "Only cookies are encrypted",
        "Site data and history will be too, once Sanderling need not go back to a version that cannot read them.",
      ];
    default:
      return [
        "Not encrypted on this computer",
        "Sanderling found no place for a key: on Linux an unlocked keyring, such as GNOME Keyring or KWallet. Other users of this computer cannot read the files.",
      ];
  }
}

function privacy() {
  const hour = 3600;
  const parts = [];
  if (!state.sandbox) {
    parts.push(
      card(
        row(
          "Pages run without the sandbox",
          "A page that takes over the engine could reach your files. Counts from the next start.",
          button("sandbox", "Turn the sandbox on", () => set("sandbox", true), "main"),
        ),
      ),
      space(),
    );
  }
  parts.push(
    card(
      toggle("ad_blocking", "Block ads and trackers"),
      toggle("pop_up_blocking", "Block pop-ups"),
      toggle(
        "privacy_control",
        "Tell sites not to sell or share my data",
        "With Global Privacy Control, which many companies must follow in California and some other places. Counts for a page once it loads again.",
      ),
    ),
    ...passkeys(),
    heading("Cookies and site data"),
    card(row(...sealing())),
    space(),
    ...siteData(),
    heading("History"),
    card(
      toggle("keep_history", "Keep history", "For suggestions in the address bar."),
      risky(
        "history hour",
        "The last hour",
        null,
        "Clear",
        "Clear the history of the last hour?",
        () => wish({ clear_history: hour }),
      ),
      risky(
        "history day",
        "The last 24 hours",
        null,
        "Clear",
        "Clear the history of the last 24 hours?",
        () => wish({ clear_history: 24 * hour }),
      ),
      risky("history all", "All history", null, "Clear", "Clear all history?", () =>
        wish({ clear_history: null }),
      ),
    ),
    heading("More"),
    card(
      row(
        "Cached files",
        "Copies of pictures and other files that make pages open faster.",
        button("cache", "Clear", async (event) => {
          const { target } = event;
          target.disabled = true;
          if (await wish("clear_cache")) document.querySelector('[data-name="cache"]').textContent = "Cleared";
        }),
      ),
      toggle(
        "guess_links",
        "Get pages ready before the click",
        "When the mouse rests on a link. The site can see that its page was fetched.",
      ),
      toggle(
        "machine_code_on_disk",
        "Keep compiled scripts",
        "Sites you come back to start sooner after a restart. Clearing the history or cookies deletes them.",
      ),
      ...usageReport(),
    ),
  );
  return parts;
}

const KINDS = [
  ["camera", "Camera"],
  ["microphone", "Microphone"],
  ["location", "Location"],
  ["notifications", "Notifications"],
];

/** What a site may do, with what `state.site_permissions` has for it. */
function sitePermission(site, [kind, label]) {
  const options = [["Ask", null], ["Allow", true], ["Block", false]];
  const now = state.site_permissions[site]?.[kind] ?? null;
  const select = make("select", { "data-name": `${kind} ${site}`, "aria-label": `${label} for ${site}` });
  select.append(...options.map(([text], index) => make("option", { value: index }, text)));
  select.selectedIndex = options.findIndex(([, value]) => value === now);
  select.onchange = () => wish({ permit: [site, kind, options[select.selectedIndex][1]] });
  return make("label", {}, label, select);
}

function addSite() {
  const input = make("input", {
    "data-name": "new site",
    "aria-label": "Address of a site",
    placeholder: "example.com",
    spellcheck: false,
  });
  const pick = (name, label, options) => {
    const select = make("select", { "aria-label": label });
    select.append(...options.map(([value, text]) => make("option", { value }, text)));
    select.value = adding[name];
    select.onchange = () => (adding[name] = select.value);
    return select;
  };
  const how = pick("how", "Allow or block", [["allow", "Allow"], ["block", "Block"]]);
  const form = make("form", {}, input, how, pick("kind", "What", KINDS), make("button", {}, "Add"));
  form.onsubmit = async (event) => {
    event.preventDefault();
    const typed = input.value.trim();
    if (!typed) return;
    if (await wish({ permit: [typed, adding.kind, adding.how === "allow"] })) field("new site").value = "";
  };
  return make("div", { className: "row" }, form);
}

function sitePermissions() {
  const decided = Object.keys(state.site_permissions).sort();
  const rows = decided.map((site) =>
    make(
      "div",
      { className: "row site" },
      make("div", { className: "words" }, site),
      make("div", { className: "kinds" }, ...KINDS.map((kind) => sitePermission(site, kind))),
      button(`reset ${site}`, "Reset", () => wish({ reset_site: site })),
    ),
  );
  return [
    card(
      toggle(
        "location_questions",
        "Sites may ask for your location",
        "Your system finds out where you are, and only while a site that you have allowed wants to know.",
      ),
      toggle(
        "notification_questions",
        "Sites may ask to show notifications",
        "Only after you have clicked something on them.",
      ),
    ),
    heading("What you have decided"),
    card(
      row(
        rows.length ? "Sites that need not ask" : "No site yet",
        "The button at the left end of the address bar shows the same for the page you are on.",
      ),
      ...rows,
      addSite(),
    ),
    heading("Exceptions"),
    list("ads_allowed_on", "Sites that may show ads", null, "example.com"),
    space(),
    list("pop_ups_allowed_on", "Sites that may open pop-ups", null, "example.com"),
    space(),
    list(
      "local_network_allowed_on",
      "Sites that may reach your network",
      "Other sites cannot reach this computer, your router or your printer.",
      "example.com",
    ),
  ];
}

function downloads() {
  return [
    card(
      row("Downloads folder", state.downloads ?? "None", button("downloads", "Change…", () => wish("choose_downloads"))),
    ),
  ];
}

const extensionWish = (what) => wish({ extension: what });

function extension(item) {
  const { id, name } = item;
  const note = make("div", {}, make("div", {}, item.description));
  const line = (text) => note.append(make("div", {}, text));
  if (item.error) line(item.error);
  if (item.permissions?.length) line(`It can: ${item.permissions.join("; ")}`);
  if (item.unsupported) line(`Sanderling does not have all it needs yet: ${item.unsupported}`);
  if (item.source) line(item.source);
  if (item.next) line(`Version ${item.next} is ready. It starts once this one has nothing to do, or with the browser.`);
  if (item.blocked) note.append(make("div", { className: "problem" }, item.blocked));
  if (item.declined) line(`Version ${item.declined} wants more permissions. "Check now" asks you again.`);
  const programs = item.programs ?? [];
  for (const { path, is_allowed } of programs) {
    line(is_allowed ? `May start this program: ${path}` : `Not allowed to start this program: ${path}`);
  }
  const controls = [];
  if (programs.length) {
    controls.push(button(`programs ${id}`, "Ask again", () => extensionWish({ forget_programs: id })));
  }
  if (id && !item.error) {
    if (item.options) {
      controls.push(button(`options ${id}`, "Options", () => extensionWish({ options: id })));
    }
    const isOn = button(`turn ${id}`, "", () => extensionWish({ [item.is_on ? "turn_off" : "turn_on"]: id }), "switch");
    isOn.setAttribute("role", "switch");
    isOn.setAttribute("aria-checked", item.is_on);
    isOn.setAttribute("aria-label", name);
    isOn.disabled = item.is_malware ?? false;
    controls.push(isOn);
  }
  if (id && item.can_remove) {
    controls.unshift(button(`remove ${id}`, "Remove", () => extensionWish({ remove: id })));
  }
  const element = row(item.version ? `${name} ${item.version}` : name, note, ...controls);
  if (item.icon) element.prepend(make("img", { src: item.icon, alt: "" }));
  return element;
}

function extensions() {
  const add = button("add extension", "Add extension…", () => extensionWish("add"), "main");
  const store = button("extension store", "Chrome Web Store", () => extensionWish("store"));
  const none = "None yet. Extensions for Chrome and Brave work here, from the Chrome Web Store and from .crx and .zip files.";
  return [
    card(row("Your extensions", extensionList.length ? null : none, store, add), ...extensionList.map(extension)),
    ...extensionUpdates(),
    ...otherBrowsers(),
  ];
}

function extensionUpdates() {
  const now = state.extension_updates;
  if (!now || !extensionList.length) return [];
  const isOn = button("extension updates", "", () => set("extension_updates", !now.is_on), "switch");
  isOn.setAttribute("role", "switch");
  isOn.setAttribute("aria-checked", now.is_on);
  isOn.setAttribute("aria-label", "Update extensions automatically");
  const check = button("check extensions", "Check now", () => extensionWish("update"));
  return [
    heading("Newer versions"),
    card(
      row(
        "Update extensions automatically",
        `${now.status} The Chrome Web Store, or the server of an extension's maker, learns which ones you have. Files that are not signed stay as they are. The store also says which ones are malware, and Sanderling turns those off.`,
        check,
        isOn,
      ),
    ),
  ];
}

function lookForExtensions() {
  if (part()[0] === "extensions" && state?.can_import) extensionWish("look");
}

function otherBrowsers() {
  if (!state.can_import) return [];
  if (!moves.profiles.length) {
    const text = moves.is_looking ? "Looking…" : "Brave and Chrome have no extensions on this computer.";
    return [heading("From Brave or Chrome"), card(row(text))];
  }
  return moves.profiles.flatMap((profile, index) => {
    const { browser, name, items, error } = profile;
    const left = items.filter((item) => item.can_move && !item.state);
    const all = left.length > 1
      ? button(`move all ${index}`, "Move all", () => extensionWish({ move_from: index }), "main")
      : null;
    const top = row(
      "Move your extensions here",
      error ?? `They keep their settings, sign-ins and files. ${browser} keeps its copy.`,
      all,
    );
    return [
      heading(name ? `From ${browser}: ${name}` : `From ${browser}`),
      card(top, ...items.map((item) => otherExtension(item, index, browser))),
    ];
  });
}

function otherExtension(item, profile, browser) {
  const { id, name, state } = item;
  const act = () => extensionWish({ move_from: profile, id });
  const title = item.version ? `${name} ${item.version}` : name;
  const note = make("div");
  const line = (text, className = "") => note.append(make("div", { className }, text));
  if (item.error) line(item.error, "problem");
  if (item.result && state === "here") line(item.result);
  else for (const text of item.notes) line(text);
  const control = (label, kind) => {
    const it = button(`move ${profile} ${id}`, label, act, kind);
    it.setAttribute("aria-label", `${label} ${name}`);
    return it;
  };
  let element;
  if (state === "here" && item.result) {
    element = row(title, note, make("span", { className: "note" }, "Moved"));
  } else if (state === "here" && item.can_move) {
    element = risky(
      `move ${profile} ${id}`,
      title,
      note,
      "Replace…",
      `Replace the one in Sanderling, and what it has saved here, with the one from ${browser}?`,
      act,
    );
    if (asking !== `move ${profile} ${id}`) element.lastChild.before(make("span", { className: "note" }, "In Sanderling"));
  } else {
    const isBusy = state === "moving" || state === "waiting";
    const label = { moving: "Moving…", waiting: "Waiting…" }[state] ?? (item.error ? "Try again" : "Move");
    const move = item.can_move ? control(label) : null;
    if (move) move.disabled = isBusy;
    element = row(title, note, ...(move ? [move] : []));
  }
  if (item.icon) element.prepend(make("img", { src: item.icon, alt: "" }));
  return element;
}

const ownKeyWish = (what) => wish({ own_key: what });

/** What the browser asks in a window of its own can be refused there, so what shows is what is set. */
function pick(name, title, note, options, now, act) {
  const select = make("select", { "data-name": name, "aria-label": title });
  select.append(...options.map(([label], index) => make("option", { value: index }, label)));
  select.selectedIndex = options.findIndex(([, value]) => value === now);
  select.onchange = async () => {
    await act(options[select.selectedIndex][1]);
    show();
  };
  return row(title, note, select);
}

function ai() {
  const { key, features, models, limits, is_possible, trial } = state.own_key;
  const about = card(
    row(
      "On this computer",
      "Sanderling uses small models that run here. They need no account, and nothing you type leaves this computer for them.",
    ),
  );
  const add = button("own_key", "Add a key…", () => ownKeyWish("add"));
  if (!key) {
    add.disabled = !is_possible;
    const note = is_possible
      ? "For better results, some features can ask a large online model of Anthropic or OpenAI. You pay them for it, and can set a limit here."
      : state.sealing === "later"
        ? "Not yet: a key must be encrypted, and an older version that is still here could not read that. The next updates change it."
        : "Sanderling found no safe place for a key on this computer: on Linux an unlocked keyring, such as GNOME Keyring or KWallet.";
    return [about, heading("Large online model"), card(row("Use your own API key", note, add))];
  }
  const spent = key.spent > 0 && key.spent < 0.01 ? "less than $0.01" : `$${key.spent.toFixed(2)}`;
  const switches = features.map(({ id, name, sends, needs, is_on }) => {
    const control = button(`own_key ${id}`, "", () => ownKeyWish({ feature: [id, !is_on] }), "switch");
    control.setAttribute("role", "switch");
    control.setAttribute("aria-checked", is_on);
    control.setAttribute("aria-label", name);
    control.disabled = Boolean(needs);
    return row(name, needs ? `Needs a key of ${needs}.` : `Sends ${sends}.`, control);
  });
  return [
    about,
    heading("Large online model"),
    card(
      ...key.of.map(({ id, name, end }) => risky(
        `own_key ${id}`,
        `Your ${name} API key, ending in ${end}`,
        `Encrypted on this computer. It goes only to ${name}, and never to websites, extensions or us.`,
        "Remove",
        `This takes the key off this computer. To make it useless everywhere, delete it at ${name} too.`,
        () => ownKeyWish({ remove: id }),
      )),
      ...(key.of.length < 2 ? [row("Another company", "A key from both lets you choose between their models.", add)] : []),
      pick("own_key model", "Model", "Larger ones answer better and cost more.", models.map(({ id, name }) => [name, id]), key.model, (id) => ownKeyWish({ model: id })),
      pick("own_key limit", "Limit for a month", `${key.spent ? `About ${spent} spent this month.` : "Nothing spent this month."} Sanderling stops before it could go past the limit.`, limits.map((limit) => [`$${limit}`, limit]), key.limit, (limit) => ownKeyWish({ limit })),
    ),
    heading("What may use it"),
    card(...switches),
    ...(trial === null ? [] : [heading("Compare models"), card(row("The same wishes for each", trial || "Asks the model that is chosen above.", button("own_key trial", "Start…", () => ownKeyWish("trial"))))]),
  ];
}

function performance() {
  const minutes = (count) => (count === 1 ? "1 minute" : `${Math.round(count * 10) / 10} minutes`);
  const times = [1, 3, 5, 10, 30, 60].map((count) => [minutes(count), count]);
  const all = withNow("sleep_after_minutes", [...times, ["Never", 0]], minutes);
  return [
    card(
      choice(
        "sleep_after_minutes",
        "Put unused tabs to sleep after",
        "Gives their memory back. They load again when you return.",
        // The rest is in order.
        [...all.filter(([, value]) => value), ...all.filter(([, value]) => !value)],
      ),
      toggle(
        "gmail_ahead",
        "Load Gmail when Sanderling starts",
        "It then opens at once if you are signed in, but takes about 2 GB of memory until you open it. "
          + "It is let go after an hour, or sooner if memory gets short. Google sees it as a visit.",
      ),
      toggle("webgl", "3D graphics (WebGL)", "Counts from the next start."),
      toggle(
        "hardware_decoding",
        "Play videos on the graphics card",
        "Saves power. Turn it off if videos look wrong. Counts from the next video.",
      ),
    ),
  ];
}

function updates() {
  const now = state.updates;
  const news = [
    row("What's new", "What the last versions have brought.", button("news", "Show", () => wish("show_news"))),
    toggle("whats_new", "Show what's new after an update", "Opens once, in a tab of its own."),
  ];
  if (!now) return [card(row(`Sanderling ${state.version}`, "This copy does not update itself."
    + (state.no_updates_hint ? ` ${state.no_updates_hint}.` : "")), ...news)];
  const act = now.is_ready
    ? make("button", { className: "main", disabled: now.is_busy, onclick: () => wish("restart") }, "Restart")
    : make("button", { disabled: !now.is_on, onclick: () => wish("check_for_updates") }, "Check now");
  let note = null;
  if (now.is_blocked) note = "No news about updates for 30 days. Please get it from sanderlingbrowser.com.";
  else if (now.is_ready) note = now.is_busy ? "Restart once the downloads are done." : "Restart to use it. Your tabs come back.";
  const automatic = button("updates", "", () => set("updates", !now.is_on), "switch");
  automatic.setAttribute("role", "switch");
  automatic.setAttribute("aria-checked", now.is_on);
  automatic.setAttribute("aria-label", "Automatic updates");
  return [card(row(now.status, note, act), row("Automatic updates", null, automatic), ...news)];
}

// Showing

/** Nothing about keys as long as no feature uses them. */
const parts = () => PARTS.filter(([path]) => path !== "ai" || state.own_key);

function part() {
  const name = location.pathname.slice(1);
  return parts().find(([path]) => path === name) ?? PARTS[0];
}

function show() {
  if (!state) return;
  // This page is as large as the rest of the browser, and not as other pages.
  document.documentElement.style.fontSize = `${(16 * state.interface_size) / state.zoom}px`;
  document.body.hidden = false;
  const [path, title, build] = part();
  document.title = path ? `Settings - ${title}` : "Settings";
  document.getElementById("version").textContent = `Sanderling ${state.version}`;
  document.getElementById("parts").replaceChildren(
    ...parts().map(([other, label]) => {
      const link = make("a", { href: `/${other}` }, label);
      if (other === path) link.setAttribute("aria-current", "page");
      return link;
    }),
  );

  const main = document.getElementById("part");
  const typed = new Map();
  for (const input of main.querySelectorAll("input[data-name]")) typed.set(input.dataset.name, input.value);
  const focused = document.activeElement?.dataset?.name;
  const [start, end] = [document.activeElement?.selectionStart, document.activeElement?.selectionEnd];

  main.replaceChildren(make("h2", {}, title), ...build());

  for (const [name, value] of typed) {
    const input = field(name);
    if (input) input.value = value;
  }
  if (focused) {
    const control = main.querySelector(`[data-name="${CSS.escape(focused)}"]`);
    control?.focus({ preventScroll: true });
    if (start != null && control?.setSelectionRange) control.setSelectionRange(start, end);
  }
}

function go(path) {
  asking = editing = null;
  sites = null;
  if (path !== location.pathname) history.pushState(null, "", path);
  show();
  scrollTo(0, 0);
  lookForExtensions();
}

document.getElementById("parts").addEventListener("click", (event) => {
  const link = event.target.closest("a");
  if (!link || event.button || event.ctrlKey || event.metaKey || event.shiftKey) return;
  // Links to websites open as everywhere else.
  if (link.protocol !== location.protocol) return;
  event.preventDefault();
  go(link.pathname);
});
addEventListener("popstate", () => {
  asking = null;
  sites = null;
  show();
  lookForExtensions();
});
// Sites may have stored something while another tab was in front.
document.addEventListener("visibilitychange", () => {
  if (!document.hidden && sites) loadSites();
});

// The user may come back from the settings of the system. The browser looks there again, and says so
// if something has changed. Showing everything again right now could take a button from under the mouse.
addEventListener("focus", () => send("get").catch(() => {}));

window.refresh().then(lookForExtensions);
