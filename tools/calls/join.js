// node join.js chromium|plain|ours zoom|meet|teams LINK
const { chromium } = require('playwright');
const fs = require('fs'), path = require('path');
const [, , which, service, link] = process.argv;
const NAME = which === 'ours' ? 'Sanderling test' : 'Chromium test';
// Chromium with our name and without what we lack, so that sites give both the same code.
const USER_AGENT = 'Mozilla/5.0 (X11; Linux x86_64; rv:153.0) Gecko/20100101 Servo/0.9.0 Sanderling/0.1.0 Firefox/153.0';
const LACKS = `for (const name of ['VideoFrame', 'VideoDecoder', 'VideoEncoder', 'AudioData', 'AudioDecoder', 'AudioEncoder', 'EncodedVideoChunk', 'MediaStreamTrackProcessor', 'MediaStreamTrackGenerator', 'VideoTrackGenerator', 'RTCRtpScriptTransform', 'WebTransport', 'CaptureController', 'documentPictureInPicture', 'chrome', 'NavigatorUAData']) delete self[name];
  delete (self.Navigator ?? self.WorkerNavigator).prototype.userAgentData;
  for (const type of [self.HTMLCanvasElement, self.OffscreenCanvas]) if (type) {
    const real = type.prototype.getContext;
    type.prototype.getContext = function (name, options) { return real.call(this, name, options && { ...options, failIfMajorPerformanceCaveat: false }); };
  }
`;
const started = Date.now();
const say = (kind, text = '') => console.log(`${((Date.now() - started) / 1000).toFixed(1)} ${kind} ${String(text).slice(0, 1600)}`);
// Playwright throws when a frame goes at the wrong moment.
process.on('uncaughtException', error => say('PLAYWRIGHT', error.message.slice(0, 200)));
process.on('unhandledRejection', error => say('PLAYWRIGHT', String(error && error.message).slice(0, 200)));
const seen = new Map();
const once = (kind, text) => { const key = kind + text; seen.set(key, (seen.get(key) || 0) + 1); if (seen.get(key) === 1) say(kind, text); };
const wait = seconds => new Promise(done => setTimeout(done, seconds * 1000));
const place = address => { try { const url = new URL(address); return url.host + url.pathname.slice(0, 80); } catch { return address.slice(0, 80); } };

(async () => {
  let browser, context;
  if (which === 'ours') {
    browser = await chromium.connectOverCDP('http://127.0.0.1:9333', { timeout: 30000 });
    context = await browser.newContext();
  } else {
    browser = await chromium.launch({ headless: false, args: ['--use-fake-device-for-media-stream', '--use-fake-ui-for-media-stream'] });
    context = await browser.newContext(which === 'plain' ? { userAgent: USER_AGENT } : {});
  }
  await context.addInitScript({ path: path.join(__dirname, 'spy.js') });
  // It goes into workers too, and needs its own text for that.
  const canvases = (which === 'plain' ? LACKS : '') + fs.readFileSync(path.join(__dirname, 'canvases.js'), 'utf8');
  await context.addInitScript(`{ const SPY_SOURCE = ${JSON.stringify(canvases)}; ${canvases} }`);
  const hosts = new Set();
  const watch = page => {
    page.on('console', message => {
      const text = message.text();
      if (text.startsWith('SPY ')) once('', text);
      else if (['error', 'warning', 'warn'].includes(message.type())) once('console.' + message.type(), text.slice(0, 400));
    });
    page.on('pageerror', error => once('ERROR', (error.stack || error.message).slice(0, 700)));
    page.on('request', request => { try { hosts.add(new URL(request.url()).host); } catch {} });
    page.on('requestfailed', request => once('FAILED', `${place(request.url())} ${request.failure()?.errorText}`));
    page.on('response', answer => { if (answer.status() >= 400) once('STATUS', `${answer.status()} ${place(answer.url())}`); });
    page.on('websocket', socket => once('SOCKET', place(socket.url())));
    page.on('crash', () => say('CRASH'));
  };
  context.on('page', watch);
  if (service === 'meet') {
    // Meet keeps its own log to itself. This prints it, and nothing else of its code changes.
    await context.route(address => /\/_\/js\//.test(address.pathname) || address.href.includes('mss-static'), async route => {
      try {
        const answer = await route.fetch();
        let body = await answer.text();
        const before = body.length;
        body = body.replace(/(\b\w+=function\(a,\{level:b,message:c\}\)\{)/, '$1try{console.log("SPY meet "+b+" "+a.name.split(".").pop()+": "+String(c).slice(0,600))}catch(e){}')
          .replace(/(withError\(a\)\{return\{log:b=>\{)/, '$1try{console.log("SPY meet error "+(a&&a.stack||a).toString().slice(0,900))}catch(e){}');
        if (body.length !== before) say('Reading the log of Meet');
        await route.fulfill({ response: answer, body });
      } catch (error) { once('ROUTE', error.message.slice(0, 200)); await route.continue().catch(() => {}); }
    });
  }
  let page = await context.newPage();
  page.on('framedetached', frame => say('DETACHED', `${place(frame.url())} main ${frame === page.mainFrame()} parent ${!!frame.parentFrame()}`));
  page.on('framenavigated', frame => say('NAVIGATED', `${place(frame.url())} main ${frame === page.mainFrame()} ${page.frames().length}`));

  const text = async () => {
    const parts = [];
    for (const frame of page.frames()) parts.push(await Promise.race([frame.evaluate(() => document.body ? document.body.innerText : ''), wait(8).then(() => '(no answer)')]).catch(error => '(' + error.message.slice(0, 80) + ')'));
    return parts.join(' / ').replace(/\s+/g, ' ');
  };
  let number = 0;
  const look = async name => {
    if (page.frames().length > 1) once('FRAMES', page.frames().map(frame => place(frame.url())).join(' '));
    say('LOOK', `${name} ${place(page.url())} ${(await text()).slice(0, name === 'after' ? 250 : 700)}`);
    const picture = await page.screenshot({ type: 'jpeg', quality: 50, timeout: 20000 }).catch(error => (say('no picture', error.message.slice(0, 200)), null));
    if (picture) if (!/after/.test(name) || number < 9) console.log(`PICTURE ${service}-${which}-${++number}-${name} ${picture.toString('base64')}`);
  };
  const robots = async () => {
    const all = await text();
    if (/not a robot|unusual traffic|verify you are human|captcha/i.test(all) || page.frames().some(frame => /recaptcha\/(api2|enterprise)\/bframe|hcaptcha|challenges\.cloudflare/.test(frame.url()))) say('NOTE', 'a robot check may be on the page');
  };
  // Presses the first of these that is there, in any frame.
  const press = async (names, seconds = 20) => {
    const end = Date.now() + seconds * 1000;
    while (Date.now() < end) {
      for (const open of context.pages()) for (const frame of open.frames()) for (const name of names) {
        const pattern = new RegExp(name, 'i');
        for (const found of [frame.getByRole('button', { name: pattern }), frame.getByRole('link', { name: pattern }), frame.getByText(pattern)]) {
          const first = found.first();
          if (await first.isVisible().catch(() => false)) {
            page = open;
            const error = await first.click({ timeout: 5000 }).then(() => null, error => error.message.slice(0, 200));
            say('PRESS', `${name}${error ? ' failed: ' + error : ''}`);
            if (!error) return true;
          }
        }
      }
      await wait(0.5);
    }
    say('NOT THERE', names.join(' | '));
    return false;
  };
  const fill = async (selectors, value, seconds = 25) => {
    const end = Date.now() + seconds * 1000;
    while (Date.now() < end) {
      for (const frame of page.frames()) for (const selector of selectors) {
        const field = frame.locator(selector).first();
        if (await field.isVisible().catch(() => false)) {
          const error = await field.fill(value, { timeout: 5000 }).then(() => null, error => error.message.slice(0, 200));
          say('FILL', `${selector}${error ? ' failed: ' + error : ''}`);
          if (!error) return true;
        }
      }
      await wait(0.5);
    }
    say('NO FIELD', selectors.join(' | '));
    return false;
  };
  const measure = async name => {
    for (const frame of page.frames()) {
      const result = await Promise.race([frame.evaluate(async () => {
        const films = [...document.querySelectorAll('video')].map(film => `${film.videoWidth}x${film.videoHeight}@${film.currentTime.toFixed(1)}${film.paused ? ' paused' : ''}`);
        const canvases = [...document.querySelectorAll('canvas')].map(canvas => `${canvas.width}x${canvas.height}`);
        const numbers = [];
        for (const peer of self.peers || []) {
          const stats = await peer.getStats();
          const list = [];
          stats.forEach(one => {
            if (one.type === 'inbound-rtp') list.push(`in ${one.kind} ${one.packetsReceived}p lost ${one.packetsLost} frames ${one.framesDecoded ?? '-'} energy ${one.totalAudioEnergy ?? '-'}`);
            if (one.type === 'outbound-rtp') list.push(`out ${one.kind} ${one.packetsSent}p frames ${one.framesEncoded ?? '-'}`);
            if (one.type === 'data-channel') list.push(`channel ${one.label} ${one.state} ${one.messagesReceived}/${one.messagesSent}`);
          });
          numbers.push(`${peer.connectionState}: ${list.join('; ')}`);
        }
        return JSON.stringify({ films, canvases, numbers });
      }), wait(10).then(() => 'no answer')]).catch(error => error.message.slice(0, 150));
      if (result !== '{"films":[],"canvases":[],"numbers":[]}') say('MEASURE', `${name} ${place(frame.url())} ${result}`);
    }
  };

  const flows = {
    async zoom() {
      await press(['^accept (all )?cookies', '^reject all'], 5);
      await press(['^join$']);
      await wait(4);
      await look('launch');
      await press(['launch meeting'], 5);
      // The first time the page may still be trying to open the program.
      for (let times = 0; times < 3; times++) {
        await wait(4);
        if (!/\/j\//.test(page.url()) || !await press(['^join from (your )?browser$'], 6)) break;
      }
      await wait(8);
      const number = page.url().match(/\/j\/(\d+)(\?[^#]*)?/);
      if (number) {
        // The button does nothing here, so open the page that it leads to.
        await page.goto(`https://app.zoom.us/wc/join/${number[1]}${number[2] || ''}`, { timeout: 60000, waitUntil: 'domcontentloaded' }).catch(error => say('goto', error.message.slice(0, 200)));
        await wait(25);
      }
      await look('name');
      await press(['i agree', '^agree$'], 3);
      await fill(['#input-for-name', 'input[name="inputname"]', 'input[type="text"]'], NAME);
      await press(['^join$']);
    },
    async meet() {
      // Nobody gets in before the host.
      for (let times = 0; times < 25; times++) {
        const there = /^https:\/\/meet\.google/.test(page.url()) && await Promise.race([page.locator('input[type="text"]').first().waitFor({ state: 'visible', timeout: 12000 }).then(() => true, () => false)]);
        if (there) break;
        await wait(12);
        await page.goto(link, { timeout: 60000, waitUntil: 'domcontentloaded' }).catch(error => say('goto', error.message.slice(0, 200)));
      }
      await look('name');
      await press(['^accept all', '^got it', '^dismiss'], 4);
      await press(['continue without (a )?(microphone|camera)'], 2);
      await fill(['input[aria-label*="name" i]', 'input[type="text"]'], NAME);
      await press(['ask to join', 'join now', '^join$']);
    },
    // Only to look at.
    async page() {
      await press(['^accept'], 5);
      await press(['^start', '^begin', '^run', '^continue', '^next', '^test'], 8);
    },
    async teams() {
      await press(['continue on this browser', 'join on the web', 'use the web app'], 30);
      await wait(10);
      await look('name');
      await fill(['input[data-tid="prejoin-display-name-input"]', 'input[placeholder*="name" i]', 'input[type="text"]'], NAME, 40);
      if (!await press(['^join now$'], 8)) await press(['continue without audio or video'], 5);
      await press(['^join now$'], 10);
    },
  };
  await page.goto(link, { timeout: 90000, waitUntil: 'domcontentloaded' }).catch(error => say('goto', error.message.slice(0, 300)));
  await wait(6);
  await look('open');
  await robots();
  await flows[service]();
  // Somebody has to let the guest in.
  const waits = ['meet', 'teams'].includes(service) ? [10, 20, ...Array(18).fill(30)] : [10, 10, 15, 25];
  for (const seconds of waits) {
    await wait(seconds);
    await look('after');
    await measure('after');
    await robots();
  }
  say('HOSTS', [...hosts].sort().join(' '));
  process.exit(0);
})().catch(error => { say('FATAL', error.stack); process.exit(1); });
