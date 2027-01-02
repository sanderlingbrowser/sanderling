// The walk itself is drawn in Rust (walk/). Here is what stands around it.
import init, { Heights, open_map, straighten } from './walk.js';

const $ = id => document.getElementById(id), view = $('view'), flat = $('flat');
const still = matchMedia('(prefers-reduced-motion: reduce)').matches;
const touch = matchMedia('(pointer: coarse)').matches;
const map = new URLSearchParams(location.search).get('map');
/** Points of the map from west to east, at most. */
const WIDEST = 4096;

$('how').textContent = touch ? 'Tap where you want to walk. Drag to look around.'
  : 'Arrow keys or W A S D to walk, Shift to run. Drag to look around, scroll to rise.';

const say = (text, part) => {
  $('lead').textContent = text;
  $('part').hidden = part === undefined;
  if (part > 0) $('part').value = part; else $('part').removeAttribute('value');
};
const shown = () => new Promise(done => setTimeout(done, 30));
const ask = async (path, more = '') => {
  const answer = await fetch(`/${path}?map=${map}${more}`);
  if (!answer.ok) throw new Error(path);
  return answer;
};
const picture = async answer =>
  createImageBitmap(new Blob([await answer.arrayBuffer()]), { colorSpaceConversion: 'none', premultiplyAlpha: 'none' });

/** Does some work for each of a list, a few at a time. Returns how many worked out. */
const each = async (list, work, heard) => {
  let next = 0, done = 0, good = 0;
  const hand = async () => {
    while (next < list.length) {
      const n = next++;
      try { await work(list[n], n); good++; } catch { /* That piece stays empty. */ }
      heard(++done / list.length);
    }
  };
  await Promise.all(Array.from({ length: 8 }, hand));
  return good;
};

const longitude = (zoom, column) => column / 2 ** zoom * 360 - 180;
const latitude = (zoom, row) => Math.atan(Math.sinh(Math.PI * (1 - 2 * row / 2 ** zoom))) * 180 / Math.PI;

/** Draws the map flat, and returns where on Earth it lies: west, south, east, north. */
const draw = async about => {
  const pen = flat.getContext('2d', { willReadFrequently: true });
  if (about.scan) {
    const [file] = await Promise.all([ask('_piece', '&n=0').then(a => a.arrayBuffer()), init()]);
    say('Laying the sheet flat', 0);
    await shown();
    const sheet = straighten(new Uint8Array(file), WIDEST);
    if (!sheet) throw new Error('this scan does not say where it lies');
    const bounds = sheet.bounds(), pixels = new Uint8ClampedArray(sheet.pixels().buffer);
    flat.width = WIDEST; flat.height = pixels.length / 4 / WIDEST;
    pen.putImageData(new ImageData(pixels, WIDEST), 0, 0);
    return bounds;
  }
  const [zoom, left, top] = about.first, [, right, bottom] = about.last;
  const across = right - left + 1, down = bottom - top + 1;
  const pictures = [];
  const good = await each(about.squares, async (_, n) => {
    pictures[n] = await picture(await ask('_piece', `&n=${n}`));
  }, part => say('Getting the map', part));
  if (!good) throw new Error('none of its pieces can be read');
  const finest = pictures[about.squares.findIndex((square, n) => square[0] === zoom && pictures[n])];
  const side = Math.max(1, Math.min(finest?.width ?? 256, Math.floor(WIDEST / Math.max(across, down))));
  flat.width = across * side; flat.height = down * side;
  pen.fillStyle = '#eee';
  pen.fillRect(0, 0, flat.width, flat.height);
  // Coarse ones come first, and finer ones cover them.
  about.squares.forEach(([z, column, row], n) => {
    const image = pictures[n];
    if (!image) return;
    const times = 2 ** (zoom - z), wide = side * times;
    pen.drawImage(image, (column * times - left) * side, (row * times - top) * side, wide, wide);
    image.close();
  });
  return [longitude(zoom, left), latitude(zoom, bottom + 1), longitude(zoom, right + 1), latitude(zoom, top)];
};

/** Pictures of materials, one below the other, or nothing. */
const fetch_materials = async () => {
  const file = await (await ask('_materials')).arrayBuffer();
  const count = new Uint32Array(file, 0, 1)[0], sizes = new Uint32Array(file, 4, count);
  let at = 4 + count * 4;
  const pictures = await Promise.all([...sizes].map(size => {
    const part = new Blob([new Uint8Array(file, at, size)]);
    at += size;
    return createImageBitmap(part, { colorSpaceConversion: 'none', premultiplyAlpha: 'none' });
  }));
  const side = pictures[0].width, canvas = new OffscreenCanvas(side, side * count);
  const pen = canvas.getContext('2d', { willReadFrequently: true });
  pictures.forEach((image, n) => { pen.drawImage(image, 0, n * side); image.close(); });
  return [new Uint8Array(pen.getImageData(0, 0, side, side * count).data.buffer), side];
};

const raise = async bounds => {
  const heights = new Heights(...bounds), numbers = heights.squares(), squares = [];
  for (let n = 0; n < numbers.length; n += 3) squares.push(numbers.slice(n, n + 3));
  const canvas = new OffscreenCanvas(256, 256), pen = canvas.getContext('2d', { willReadFrequently: true });
  const good = await each(squares, async ([z, x, y]) => {
    const image = await picture(await ask('_height', `&z=${z}&x=${x}&y=${y}`));
    pen.drawImage(image, 0, 0);
    image.close();
    heights.add(x, y, new Uint8Array(pen.getImageData(0, 0, 256, 256).data.buffer));
  }, part => say('Measuring the hills', part));
  if (!good) throw new Error('the elevation data cannot be reached');
  return heights;
};

const fit = () => {
  const ratio = Math.min(devicePixelRatio || 1, 2);
  return [Math.max(1, Math.round(view.clientWidth * ratio)), Math.max(1, Math.round(view.clientHeight * ratio))];
};
/** As large as the window lets it be. */
const lay = () => {
  const by = Math.min(innerWidth / flat.width, innerHeight / flat.height);
  flat.style.width = flat.width * by + 'px';
  flat.style.height = flat.height * by + 'px';
};

/** Goes on with a walk until the page closes. */
const live = place => {
  const keys = new Set();
  let run = false, wake = () => {};
  const mode = () => document.body.classList.toggle('walking', place.walking());
  const land = (x, y, heading) => { place.land_at(x, y, heading, still); mode(); view.focus(); wake(); };
  const begin = () => land(...place.start());
  $('walk').onclick = begin;
  $('leave').onclick = () => { place.leave(still); mode(); $('walk').focus(); wake(); };
  let built = true;
  $('houses').hidden = !place.houses();
  $('houses').onclick = () => {
    built = !built;
    place.show_houses(built);
    $('houses').textContent = built ? 'Hide houses' : 'Show houses';
    view.focus();
  };
  const ways = { KeyW: [0, 1], ArrowUp: [0, 1], KeyS: [0, -1], ArrowDown: [0, -1], KeyA: [-1, 0], ArrowLeft: [-1, 0], KeyD: [1, 0], ArrowRight: [1, 0] };
  addEventListener('keydown', e => {
    if (e.ctrlKey || e.metaKey || e.altKey) return;
    if (e.code === 'Escape' && place.walking()) return $('leave').click();
    if (ways[e.code] && place.walking()) { keys.add(e.code); e.preventDefault(); }
    run = e.shiftKey;
  });
  addEventListener('keyup', e => { keys.delete(e.code); run = e.shiftKey; });
  addEventListener('blur', () => keys.clear());

  const fingers = new Map();
  let moved = 0, spread = 0;
  view.onpointerdown = e => {
    view.setPointerCapture(e.pointerId);
    fingers.set(e.pointerId, [e.clientX, e.clientY]);
    if (fingers.size === 1) moved = 0;
    spread = 0;
  };
  view.onpointermove = e => {
    const last = fingers.get(e.pointerId);
    if (!last) return;
    const dx = e.clientX - last[0], dy = e.clientY - last[1];
    fingers.set(e.pointerId, [e.clientX, e.clientY]);
    moved += Math.abs(dx) + Math.abs(dy);
    if (fingers.size > 1) {
      const [a, b] = [...fingers.values()], wide = Math.hypot(a[0] - b[0], a[1] - b[1]);
      if (spread) place.zoom(spread / wide);
      spread = wide;
    } else if (moved > 6) {
      if (place.walking()) place.turn(dx * .005, dy * .004);
      else place.pan(dx / view.clientHeight, dy / view.clientHeight);
    }
    wake();
  };
  view.onpointerup = view.onpointercancel = e => {
    if (e.type === 'pointerup' && moved <= 6 && fingers.size === 1) {
      place.press(e.clientX / view.clientWidth, e.clientY / view.clientHeight, still);
      mode();
    }
    fingers.delete(e.pointerId);
    wake();
  };
  view.addEventListener('wheel', e => {
    e.preventDefault();
    place.zoom(Math.exp(Math.sign(e.deltaY) * Math.min(Math.abs(e.deltaY), 120) * .0016));
    wake();
  }, { passive: false });

  let last = 0, running = false;
  const frame = now => {
    const seconds = Math.min((now - last) / 1000, .1);
    last = now;
    let right = 0, ahead = 0;
    for (const key of keys) { right += ways[key][0]; ahead += ways[key][1]; }
    place.step(right, ahead, run, seconds);
    place.draw(...fit());
    $('needle').setAttribute('transform', `rotate(${-place.heading() * 180 / Math.PI})`);
    running = place.moving();
    if (running) requestAnimationFrame(frame);
  };
  wake = () => {
    if (running) return;
    running = true;
    last = performance.now();
    requestAnimationFrame(frame);
  };
  new ResizeObserver(() => wake()).observe(view);
  return { begin, land };
};

const start = async () => {
  const about = await (await ask('_map')).json();
  $('site').textContent = about.site;
  const bounds = await draw(about);
  lay();
  addEventListener('resize', lay);
  say('Step into it, at your own height.');
  $('ready').hidden = false;

  let begun = false;
  const enter = async spot => {
    if (begun) return;
    begun = true;
    $('ready').hidden = true;
    say('Measuring the hills', 0);
    try {
      await init();
      const materials = fetch_materials().catch(() => null);
      const heights = await raise(bounds);
      say('Raising the hills', 0);
      await shown();
      const pixels = flat.getContext('2d').getImageData(0, 0, flat.width, flat.height);
      view.hidden = false;
      [view.width, view.height] = fit();
      const place = await open_map(view, new Uint8Array(pixels.data.buffer), pixels.width, heights, !!about.scan);
      if (!place.is_new()) {
        say('Fetching stone, brick and wood', 0);
        const found = await materials;
        if (found) place.dress(...found);
      }
      const { begin, land } = live(place);
      if (!place.houses()) document.querySelectorAll('.old').forEach(part => { part.hidden = true; });
      flat.hidden = true;
      flat.width = flat.height = 1;
      $('ready').hidden = false;
      say('Step into it, at your own height.');
      if (spot) land(...spot, 0); else begin();
    } catch (error) { failed(error); }
  };
  $('walk').onclick = () => enter();
  flat.onclick = e => {
    const at = flat.getBoundingClientRect();
    enter([(e.clientX - at.left) / at.width, (e.clientY - at.top) / at.height]);
  };
};

const failed = error => {
  console.error(error);
  $('ready').hidden = true;
  say(`This map could not be opened: ${error?.message ?? error}.`);
};
start().catch(error => failed(error.message === '_map' ? new Error('go back to the page with the map, and press the button there again') : error));
