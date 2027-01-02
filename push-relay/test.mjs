// Tries the relay in Cloudflare's own program for local tests: `node test.mjs http://127.0.0.1:8787`.
// The relay has to run there, see README.md. It can also try the real one, by its address.
import assert from 'node:assert/strict';
import { generateKeyPairSync, randomBytes, sign } from 'node:crypto';
import http from 'node:http';
import https from 'node:https';

const relay = process.argv[2];
const origin = 'https://push.sanderlingbrowser.com';
const base64 = bytes => Buffer.from(bytes).toString('base64url');
const sleep = time => new Promise(done => setTimeout(done, time));

// Node's own WebSocket cannot send headers, so this speaks as much of the protocol as is needed.
class Browser {
  heard = []; waiters = [];
  constructor(secret) { this.secret = secret; }
  async open() {
    const request = (relay.startsWith('https') ? https : http).get(relay + '/browser', { headers: {
      Connection: 'Upgrade', Upgrade: 'websocket', 'Sec-WebSocket-Version': '13',
      'Sec-WebSocket-Key': randomBytes(16).toString('base64'), Authorization: 'Basic ' + Buffer.from('browser:' + this.secret).toString('base64') } });
    await new Promise((done, failed) => {
      request.on('upgrade', (_, socket, first) => {
        this.socket = socket; this.rest = first;
        socket.on('data', part => { this.rest = Buffer.concat([this.rest, part]); this.read(); });
        socket.on('error', () => {});
        this.read(); done();
      });
      request.on('response', answer => failed(new Error('status ' + answer.statusCode)));
    });
    return this;
  }
  read() {
    while (this.rest.length >= 2) {
      let length = this.rest[1] & 127, start = 2;
      if (length === 126) { if (this.rest.length < 4) return; length = this.rest.readUInt16BE(2); start = 4; }
      if (this.rest.length < start + length) return;
      const kind = this.rest[0] & 15, body = this.rest.subarray(start, start + length);
      this.rest = this.rest.subarray(start + length);
      if (kind !== 1) { this.end = kind; continue; }
      const text = body.toString();
      const message = text === 'pong' ? text : JSON.parse(text);
      const waiter = this.waiters.shift();
      waiter ? waiter(message) : this.heard.push(message);
    }
  }
  hear() {
    if (this.heard.length) return this.heard.shift();
    return Promise.race([new Promise(done => this.waiters.push(done)),
      sleep(5000).then(() => { throw new Error('the relay says nothing'); })]);
  }
  say(message) {
    const body = Buffer.from(typeof message === 'string' ? message : JSON.stringify(message));
    const mask = randomBytes(4), head = Buffer.alloc(4);
    head[0] = 0x81; head[1] = 0x80 | 126; head.writeUInt16BE(body.length, 2);
    this.socket.write(Buffer.concat([head, mask, body.map((byte, index) => byte ^ mask[index % 4])]));
  }
  leave() { this.socket.destroy(); }
}

const site = () => {
  const { privateKey, publicKey } = generateKeyPairSync('ec', { namedCurve: 'P-256' });
  const { x, y } = publicKey.export({ format: 'jwk' });
  const key = base64(Buffer.concat([Buffer.from([4]), Buffer.from(x, 'base64url'), Buffer.from(y, 'base64url')]));
  return { key, send: async (address, body, headers = {}) => {
    const claims = { aud: origin, exp: Math.floor(Date.now() / 1000) + 3600, sub: 'mailto:a@b.example' };
    const text = [{ typ: 'JWT', alg: 'ES256' }, claims].map(part => base64(JSON.stringify(part))).join('.');
    const signature = sign('sha256', Buffer.from(text), { key: privateKey, dsaEncoding: 'ieee-p1363' });
    const answer = await fetch(address.replace(origin, relay), { method: 'POST', duplex: 'half', body, headers: {
      TTL: '60', 'Content-Encoding': 'aes128gcm',
      Authorization: `vapid t=${text}.${base64(signature)}, k=${key}`, ...headers } });
    await answer.arrayBuffer();
    return answer;
  } };
};

const secret = base64(randomBytes(32));
const browser = await new Browser(secret).open();
assert.deepEqual(await browser.hear(), { known: [] });
browser.say('ping');
assert.equal(await browser.hear(), 'pong');

const [mail, chat] = [site(), site()];
const ids = [base64(randomBytes(16)), base64(randomBytes(16))];
const subscribe = async (id, key) => { browser.say({ subscribe: { id, key } }); return (await browser.hear()).subscribed?.address; };
const [toMail, toChat] = [await subscribe(ids[0], mail.key), await subscribe(ids[1], chat.key)];
assert.ok(toMail.startsWith(origin + '/m/') && toMail !== toChat);
browser.say({ subscribe: { id: ids[0], key: 'wrong' } });
assert.deepEqual(await browser.hear(), { refused: { id: ids[0] } });

// While the browser is there.
const body = randomBytes(300);
let sending = mail.send(toMail, body);
let { message } = await browser.hear();
assert.deepEqual([message.id, message.body], [ids[0], base64(body)]);
browser.say({ done: message.number });
let answer = await sending;
assert.equal(answer.status, 201);
assert.ok(answer.headers.get('location').startsWith(origin));

// What is wrong goes nowhere.
assert.equal((await chat.send(toMail, body)).status, 403, 'another site');
assert.equal((await mail.send(toMail, body, { Authorization: '' })).status, 401);
assert.equal((await mail.send(toMail, body, { TTL: 'x' })).status, 400);
assert.equal((await mail.send(toMail, body, { 'Content-Encoding': 'gzip' })).status, 415);
assert.equal((await mail.send(toMail, randomBytes(4097))).status, 413);
// Without a length.
const pieces = (count, size) => ReadableStream.from(Array.from({ length: count }, () => randomBytes(size)));
// It stops to read, and the connection can end before the answer is through.
const tooLong = await mail.send(toMail, pieces(200, 1000)).then(answer => answer.status, error => error.message);
assert.ok([413, 'terminated', 'fetch failed'].includes(tooLong), `${tooLong}`);
assert.equal((await mail.send(toMail.slice(0, -3) + 'AAA', body)).status, 404);
await assert.rejects(new Browser('short').open(), /401/);

// While it is away: in order, the topic replaces, and without time it is gone.
browser.leave();
await sleep(500);
const texts = ['one', 'two', 'three'].map(text => Buffer.from(text));
assert.equal((await mail.send(toMail, texts[0], { Topic: 'same' })).status, 201);
assert.equal((await chat.send(toChat, texts[1])).status, 201);
assert.equal((await mail.send(toMail, texts[2], { Topic: 'same' })).status, 201);
assert.equal((await mail.send(toMail, pieces(3, 100), { TTL: '0' })).status, 201);
const again = await new Browser(secret).open();
assert.deepEqual((await again.hear()).known.sort(), [...ids].sort());
const waiting = [await again.hear(), await again.hear()].map(one => one.message);
assert.deepEqual(waiting.map(one => Buffer.from(one.body, 'base64url').toString()), ['two', 'three']);
again.say({ done: waiting[0].number });
await sleep(200);

// A newer connection takes the place of the old one, and gets what was not confirmed.
const third = await new Browser(secret).open();
await third.hear();
const left = (await third.hear()).message;
assert.equal(left.number, waiting[1].number);
third.say({ done: left.number });
await sleep(200);
assert.equal(again.end, 8);

// Without a subscription.
third.say({ unsubscribe: { id: ids[0] } });
await sleep(200);
assert.equal((await mail.send(toMail, body)).status, 410);

// A sender that does not stop harms only itself.
const news = site(), third_id = base64(randomBytes(16));
const toNews = await (async () => { third.say({ subscribe: { id: third_id, key: news.key } }); return (await third.hear()).subscribed.address; })();
third.leave();
await sleep(300);
assert.equal((await news.send(toNews, texts[1])).status, 201);
// A new minute starts the count again, so there is enough for two.
const all = await Promise.all(Array.from({ length: 130 }, () => chat.send(toChat, texts[0])));
assert.ok(all.some(one => one.status === 429));
assert.equal((await news.send(toNews, texts[2])).status, 201);
const fourth = await new Browser(secret).open();
assert.deepEqual((await fourth.hear()).known.sort(), [ids[1], third_id].sort());
await sleep(1000);
const kept = fourth.heard.map(one => one.message.id);
assert.deepEqual([kept.filter(id => id === ids[1]).length, kept.filter(id => id === third_id).length], [20, 2]);
fourth.leave();

// Somebody else's mailbox is empty.
const other = await new Browser(base64(randomBytes(32))).open();
assert.deepEqual(await other.hear(), { known: [] });
other.leave();
console.log('All is well');
process.exit(0);
