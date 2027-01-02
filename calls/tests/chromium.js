// Our side against a real Chromium, which has a camera and a microphone that are made up.
//
//   cargo build -p sanderling-calls --example echo
//   node calls/tests/chromium.js <path of the example "echo"> [directory for the pictures]
//
// It needs playwright and ffprobe.
const { chromium } = require('playwright');
const { spawn, execFileSync } = require('child_process');
const http = require('http');
const path = require('path');
const readline = require('readline');

const [program, directory = '/tmp'] = process.argv.slice(2);
const check = (what, value) => {
  console.log(`${value ? 'ok  ' : 'FAIL'} ${what}`);
  if (!value) process.exitCode = 1;
};

async function run(browser, address, role) {
  console.log(`-- we ${role}`);
  const file = path.join(directory, `chromium-${role}.ivf`);
  const ours = spawn(program, [role, file], { stdio: ['pipe', 'pipe', 'inherit'] });
  const page = await browser.newPage();
  await page.goto(address);
  const tell = message => ours.stdin.write(JSON.stringify(message) + '\n');
  await page.exposeFunction('tell', tell);
  const said = [];
  let wake = () => {};
  const wait = async (what, find) => {
    const end = Date.now() + 20000;
    for (;;) {
      const found = said.find(find);
      if (found) return found;
      if (Date.now() > end) throw new Error(`waited too long: ${what}`);
      await new Promise(done => { wake = done; setTimeout(done, 500); });
    }
  };

  await page.evaluate(async offers => {
    const pc = window.pc = new RTCPeerConnection();
    window.messages = [];
    window.streams = [];
    pc.onicecandidate = ({ candidate }) => {
      if (candidate && candidate.candidate) tell({ candidate: candidate.candidate, sdpMid: candidate.sdpMid });
    };
    pc.ondatachannel = ({ channel }) => {
      channel.onmessage = ({ data }) => messages.push([channel.label, data]);
    };
    pc.ontrack = ({ track, streams }) => {
      window.streams.push(streams.map(stream => stream.id));
      const element = document.createElement(track.kind);
      element.srcObject = new MediaStream([track]);
      element.autoplay = true;
      document.body.append(element);
    };
    window.stream = await navigator.mediaDevices.getUserMedia({
      audio: true, video: { width: 640, height: 480, frameRate: 30 },
    });
    window.hear = async message => {
      if (message.candidate) return pc.addIceCandidate(message);
      if (message.type === 'offer') {
        await pc.setRemoteDescription(message);
        for (const track of stream.getTracks()) {
          if (!pc.getSenders().some(sender => sender.track === track)) pc.addTrack(track, stream);
        }
        await pc.setLocalDescription();
        tell({ type: 'answer', sdp: pc.localDescription.sdp });
      } else {
        await pc.setRemoteDescription(message);
      }
    };
    window.theirs = pc.createDataChannel('theirs', { protocol: 'echo' });
    theirs.binaryType = 'arraybuffer';
    theirs.onmessage = ({ data }) => messages.push(['theirs', data]);
    if (offers) {
      for (const track of stream.getTracks()) pc.addTrack(track, stream);
      const [transceiver] = pc.getTransceivers().filter(t => t.sender.track.kind === 'video');
      const { codecs } = RTCRtpReceiver.getCapabilities('video');
      const vp8 = codecs.filter(codec => codec.mimeType === 'video/VP8');
      transceiver.setCodecPreferences([...vp8, ...codecs.filter(codec => !vp8.includes(codec))]);
      await pc.setLocalDescription();
      tell({ type: 'offer', sdp: pc.localDescription.sdp });
    }
  }, role === 'answer');
  let last = Promise.resolve();
  readline.createInterface({ input: ours.stdout }).on('line', line => {
    const message = JSON.parse(line);
    said.push(message);
    wake();
    if (message.sdp || message.candidate) {
      last = last.then(() => page.evaluate(message => window.hear(message), message))
        .catch(error => { check(`the page takes it: ${error}`, false); });
    }
  });

  await wait('our connection', message => message.state === 'Connected');
  await page.waitForFunction(() => pc.connectionState === 'connected', null, { timeout: 20000 });
  check('both are connected', true);
  await page.waitForFunction(() => theirs.readyState === 'open' && messages.length > 0);
  const echoed = await page.evaluate(async () => {
    const sizes = [1, 1200, 65536, 262144];
    const start = messages.length;
    theirs.send('grüße');
    for (const size of sizes) theirs.send(new Uint8Array(size).fill(size % 251));
    while (messages.filter(([label]) => label === 'theirs').length < sizes.length + 1) {
      await new Promise(done => setTimeout(done, 50));
    }
    const back = messages.filter(([label]) => label === 'theirs').map(([, data]) => data);
    return back[0] === 'grüße' && sizes.every((size, index) => {
      const bytes = new Uint8Array(back[index + 1]);
      return bytes.length === size && bytes.every(byte => byte === size % 251);
    });
  });
  check('messages come back whole', echoed);
  check('our own channel works', await page.evaluate(() => messages.some(([label, data]) => label === 'ours' && data === 'hello from us')));
  check('the streams have names', await page.evaluate(() => streams.every(names => names[0] === 'echo')));

  const inbound = () => page.evaluate(async () => {
    const all = [...(await pc.getStats()).values()];
    const of = (type, kind) => all.find(stats => stats.type === type && stats.kind === kind) || {};
    const { framesDecoded, framesDropped, frameWidth, keyFramesDecoded, packetsLost } = of('inbound-rtp', 'video');
    const { framesEncoded, targetBitrate, qualityLimitationReason } = of('outbound-rtp', 'video');
    const { totalSamplesReceived, concealedSamples, totalAudioEnergy } = of('inbound-rtp', 'audio');
    const source = of('media-source', 'audio').totalAudioEnergy;
    const { tlsVersion, dtlsCipher } = all.find(stats => stats.type === 'transport');
    return { framesDecoded, framesDropped, frameWidth, keyFramesDecoded, packetsLost, framesEncoded, targetBitrate,
      qualityLimitationReason, totalSamplesReceived, concealedSamples, totalAudioEnergy, source, tlsVersion, dtlsCipher };
  });
  await page.waitForTimeout(8000);
  const first = await inbound();
  console.log(JSON.stringify(first));
  check('Chromium decodes what we send back', first.framesDecoded > 100 && first.frameWidth > 0);
  check('it hears itself', first.totalAudioEnergy > 0);
  check('its estimate of the network grows', first.targetBitrate > 600000);

  if (role === 'offer') {
    const before = said.length;
    tell({ restart: true });
    await page.waitForTimeout(5000);
    const second = await inbound();
    check('it goes on after an ICE restart', second.framesDecoded > first.framesDecoded + 60
      && said.length > before && await page.evaluate(() => pc.iceConnectionState !== 'failed' && pc.signalingState === 'stable'));
  }
  tell({ stats: true });
  const { counts, stats } = await wait('numbers', message => message.counts);
  console.log(JSON.stringify(counts));
  if (process.env.VERBOSE) console.log(stats);
  check('we got pictures and sound', counts.vp8 > 100 && counts.opus > 300);
  await page.evaluate(() => pc.close());
  await page.close();
  ours.kill();
  const frames = Number(execFileSync('ffprobe', ['-v', 'error', '-count_frames', '-select_streams', 'v',
    '-show_entries', 'stream=nb_read_frames', '-of', 'csv=p=0', file]).toString());
  check(`ffmpeg decodes ${frames} pictures`, frames > 100);
}

(async () => {
  const server = http.createServer((_, answer) => {
    answer.setHeader('content-type', 'text/html');
    answer.end('<!doctype html><title>Calls</title><body>');
  }).listen(0, '127.0.0.1');
  await new Promise(done => server.once('listening', done));
  const browser = await chromium.launch({
    args: ['--use-fake-device-for-media-stream', '--use-fake-ui-for-media-stream', '--autoplay-policy=no-user-gesture-required'],
  });
  try {
    for (const role of ['answer', 'offer']) {
      await run(browser, `http://127.0.0.1:${server.address().port}/`, role);
    }
  } catch (error) {
    check(error.stack, false);
  }
  await browser.close();
  server.close();
  process.exit();
})();
