// NSH's guest relay (`nsh-core/src/guest_relay.js`) on a fake frame and a
// clock the test moves: its pacing and the URL it loads, apart from any
// browser (`guest-browser.test.mjs` runs it in Chromium).
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import test from 'node:test';

const source = await readFile(new URL('../../nsh-core/src/guest_relay.js', import.meta.url), 'utf8');

/** A relay of `config` on a fake frame, on the clock `clock.at` (ms). */
function relay(config, clock) {
  const listeners = {};
  const windowListeners = [];
  const frame = {
    contentWindow: { postMessage() {} },
    src: null,
    setAttribute() {},
    removeAttribute() {},
    addEventListener(type, f) { listeners[type] = f; },
    remove() {},
  };
  const sent = [];
  class Document { hasFocus() { return false; } get activeElement() { return null; } }
  class Navigator {}
  const make = new Function(
    'performance', 'document', 'Document', 'Navigator', 'navigator', 'UserActivation',
    'addEventListener', 'removeEventListener',
    `${source}\nreturn nshGuestRelay;`,
  );
  const nshGuestRelay = make(
    { now: () => clock.at }, new Document(), Document, Navigator, new Navigator(), undefined,
    (_type, f) => windowListeners.push(f), () => {},
  );
  const r = nshGuestRelay(frame, {
    url: 'https://guest.test/', title: '', sandbox: 'allow-scripts', allow: '', maxBytes: 1024,
    credentialless: false, ...config,
  }, { send: (m) => sent.push(m) });
  return { r, frame, sent, listeners, onMessage: windowListeners[0] };
}

const fromGuest = (frame, data, ports = []) => ({ source: frame.contentWindow, origin: 'null', data, ports });
const A = 'a'.repeat(32), B = 'b'.repeat(32);

test('a clock that goes back credits no message token', () => {
  const clock = { at: 1000 };
  const { frame, sent, onMessage } = relay({ hostDocuments: true, burst: 2, perSecond: 1 }, clock);
  onMessage(fromGuest(frame, { nshGuestDocument: A }, [{ close() {} }]));
  // The burst, spent.
  onMessage(fromGuest(frame, 'one'));
  onMessage(fromGuest(frame, 'two'));
  // The clock goes back a second, then forward to where it was: no time
  // passed, so no token is due.
  clock.at = 0;
  onMessage(fromGuest(frame, 'back'));
  clock.at = 1000;
  onMessage(fromGuest(frame, 'again'));
  assert.deepEqual(sent.map((m) => m.d), ['one', 'two']);
  // A second later, one.
  clock.at = 2000;
  onMessage(fromGuest(frame, 'later'));
  assert.deepEqual(sent.map((m) => m.d), ['one', 'two', 'later']);
});

test('a clock that goes back credits no load report', () => {
  const clock = { at: 1000 };
  const { r, sent, listeners } = relay({ hostDocuments: false, burst: 1, perSecond: 1 }, clock);
  // The first load is reported (the burst); the clock goes back a second
  // and forward to where it was: no time passed, so the next ones wait.
  try {
    listeners.load();
    clock.at = 0;
    listeners.load();
    clock.at = 1000;
    listeners.load();
    assert.deepEqual(sent.filter((m) => m.t === 'load').map((m) => m.g), [1]);
  } finally {
    r.stop();
  }
});

test('window messages name the document that offered its port last (WebKitGTK)', () => {
  const { frame, sent, onMessage } = relay({ hostDocuments: true, burst: 8, perSecond: 8 }, { at: 0 });
  // Before any document offered its port there is no document to name.
  onMessage(fromGuest(frame, 'early'));
  onMessage(fromGuest(frame, { nshGuestDocument: A }, [{ close() {} }]));
  onMessage(fromGuest(frame, 'from a'));
  onMessage(fromGuest(frame, { nshGuestDocument: B }, [{ close() {} }]));
  onMessage(fromGuest(frame, 'from b'));
  assert.deepEqual(sent.map((m) => [m.t, m.id, m.g, m.d, m.c]), [
    ['msg', A, undefined, 'from a', 'window'],
    ['msg', B, undefined, 'from b', 'window'],
  ]);
});

test("the nonce comes first in the fragment, the URL's own after it", () => {
  const src = (url) => relay({ hostDocuments: false, burst: 1, perSecond: 1, url }, { at: 0 }).frame.src;
  assert.match(src('https://g.test/p?q=1'), /^https:\/\/g\.test\/p\?q=1#nsh-guest=[0-9a-f]{32}$/);
  assert.match(src('https://g.test/p#section'), /^https:\/\/g\.test\/p#nsh-guest=[0-9a-f]{32}&section$/);
  // The URL's own nsh-guest parameters are dropped: the first is NSH's.
  assert.match(src('https://g.test/p#nsh-guest=attacker&x=1&nsh-guest'), /^https:\/\/g\.test\/p#nsh-guest=[0-9a-f]{32}&x=1$/);
  assert.match(src('https://g.test/p#'), /^https:\/\/g\.test\/p#nsh-guest=[0-9a-f]{32}$/);
});

test("a document's messages wait for its load report, paced with the others", async () => {
  const clock = { at: 1000 };
  const { r, frame, sent, listeners } = relay({ hostDocuments: false, burst: 1, perSecond: 1 }, clock);
  const ports = [];
  frame.contentWindow.postMessage = (_m, _o, transferred) => ports.push(transferred[0]);
  const settle = () => new Promise((done) => setTimeout(done, 20));
  try {
    // Document 1 is reported (the burst) and opens its port.
    listeners.load();
    ports[0].postMessage({ nshGuestHello: /#nsh-guest=([0-9a-f]+)/.exec(frame.src)[1] });
    const next = new Promise((done) => { ports[0].onmessage = (m) => done(m.data.nshGuestNonce); });
    const nonce = await next;
    // Document 2 loads at once: its report waits for the rate, and so do
    // its messages (valid ones too).
    listeners.load();
    ports[1].postMessage({ nshGuestHello: nonce });
    ports[1].postMessage('{"kind":"early"}');
    await settle();
    assert.deepEqual(sent.map((m) => [m.t, m.g]), [['load', 1]]);
    // A second later its report is due: a message brings it first.
    clock.at = 2000;
    ports[1].postMessage('{"kind":"due"}');
    await settle();
    assert.deepEqual(sent.map((m) => [m.t, m.g, m.d]), [['load', 1, undefined], ['load', 2, undefined], ['msg', 2, '{"kind":"due"}']]);
  } finally {
    r.stop();
    for (const port of ports) port.close();
  }
});
