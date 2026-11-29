// Sandboxed guests (`nsh_core::guest`) in a real browser: nsh.js's relay
// (`op_guest`) in headless Chromium driven over the DevTools protocol (real
// clicks and keys), with a fake engine recording what reaches nsh.wasm's
// guest boundary. Fixtures come from a loopback server of this test that
// records each request's cookies (the host page shares their site, so only
// the sandbox and `credentialless` keep them apart).
// `node --test crates/nsh-platform-web/web/guest-browser.test.mjs`
// (`CHROME` names the browser; skipped without one).

import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { once } from "node:events";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";

const chromium = [process.env.CHROME, "chromium", "chromium-browser", "google-chrome"].filter(Boolean).find((name) => {
  try { execFileSync(name, ["--version"], { stdio: "ignore" }); return true; } catch { return false; }
});

const pause = (ms) => new Promise((r) => setTimeout(r, ms));

// The guest's half of the protocol: take the first "nsh-guest-port" from the
// parent, say hello with the nonce NSH put in the URL's fragment, then
// answer through it.
// NSH's documented guest bootstrap: read the nonce, scrub it from the URL
// at once (navigations that keep the fragment must not carry it on), say
// hello with it on the first "nsh-guest-port" from the parent, and keep the
// next nonce NSH sends first on the open port (for a successor document).
const READ_NONCE = `
const [nshFirst, ...nshOwn] = location.hash.slice(1).split("&");
const nonce = nshFirst.startsWith("nsh-guest=") ? nshFirst.slice(10) : null;
let next = null;`;
const SCRUB = `
if (nonce !== null) history.replaceState(history.state, "", location.href.split("#")[0] + (nshOwn.length ? "#" + nshOwn.join("&") : ""));`;
const TAKE = `
let port;
const onPort = (f) => addEventListener("message", (e) => {
  if (e.data === "nsh-guest-port" && e.ports[0] && !port && e.source === parent) {
    port = e.ports[0];
    port.addEventListener("message", (m) => {
      if (m.data && typeof m.data.nshGuestNonce === "string") { next = m.data.nshGuestNonce; m.stopImmediatePropagation(); }
    });
    port.start();
    port.postMessage({ nshGuestHello: nonce });
    f(port);
  }
});`;
const TAKE_PORT = READ_NONCE + SCRUB + TAKE;
// The same without the scrub (a guest that does not follow the bootstrap).
const TAKE_PORT_UNSCRUBBED = READ_NONCE + TAKE;
const waitNext = "await new Promise((r) => { const t = setInterval(() => { if (next) { clearInterval(t); r(); } }, 10); setTimeout(() => { clearInterval(t); r(); }, 500); });";

const GUEST_A = `<!doctype html><meta charset="utf-8"><title>guest A</title>
<iframe id="n" src="/nested"></iframe>
<script>${TAKE_PORT}
const report = {};
const probe = (name, f) => { try { report[name] = String(f()); } catch (e) { report[name] = "threw:" + e.name; } };
probe("origin", () => self.origin);
probe("parentDocument", () => parent.document.title);
probe("parentPlayer", () => typeof parent.nshGuestRelay + "/" + typeof parent.nsh);
probe("cookie", () => { document.cookie = "guest=1"; return document.cookie; });
probe("localStorage", () => localStorage.getItem("k"));
probe("popup", () => window.open("/popup", "_blank"));
probe("topNavigation", () => { top.location.href = "/hijack"; return "no-throw"; });
document.body.click();
onPort((port) => {
  port.onmessage = (m) => {
    if (m.data.kind === "ping") port.postMessage({ kind: "pong" });
    if (m.data.kind === "navigate") { port.postMessage({ kind: "about-to-navigate" }); location.href = "/b?slow=1#nsh-guest=" + next; }
    if (m.data.kind === "late") port.postMessage({ kind: "got-late" });
  };
  port.postMessage({ kind: "report", report });
  parent.postMessage(JSON.stringify({ kind: "window-hello" }), "*");
});
</script>`;
const NESTED = `<!doctype html><script>
top.postMessage(JSON.stringify({ kind: "nested-to-top" }), "*");
parent.parent.postMessage(JSON.stringify({ kind: "nested-to-top-2" }), "*");
</script>`;
const GUEST_B = `<!doctype html><title>guest B</title><script>${TAKE_PORT}
const got = [];
onPort((port) => {
  port.onmessage = (m) => got.push(m.data);
  setTimeout(() => port.postMessage({ kind: "report-b", got }), 400);
});
</script>`;
const SIBLING = `<!doctype html><title>sibling</title><script>${TAKE_PORT}
onPort((port) => {
  port.postMessage({ kind: "sibling" });
  for (let i = 0; i < 100; i++) port.postMessage({ kind: "flood", i });
  port.postMessage({ kind: "big", pad: "x".repeat(300 * 1024) });
  setInterval(() => port.postMessage({ kind: "tick" }), 300);
});
</script>`;
// Ticks on its port, so focus and activation are measured over time.
const TICK = `<!doctype html><title>tick</title><body style="margin:0;height:100vh;background:#cde"><button>in the guest</button><script>${TAKE_PORT}
onPort((port) => setInterval(() => port.postMessage({ kind: "tick", own: navigator.userActivation.isActive }), 50));
</script>`;
// Navigates to a document whose load never finishes (HIGH-2).
const HANG_NAV = `<!doctype html><title>hang-nav</title><script>${TAKE_PORT}
onPort((port) => {
  port.onmessage = (m) => { if (m.data.kind === "navigate") location.href = "/hang-doc"; };
  port.postMessage({ kind: "ready" });
});
</script>`;
const HANG_DOC = `<!doctype html><title>hang-doc</title><script>${TAKE_PORT}
onPort((port) => port.postMessage({ kind: "hang-doc-port" }));
setInterval(() => parent.postMessage(JSON.stringify({ kind: "forged" }), "*"), 50);
</script><img src="/hang">`;
// R2-HIGH-1 / R3-MEDIUM-2: a document that takes whatever port reaches it,
// says hello with any nonce its URL carries, reports and echoes replies.
const TAKER_SCRIPT = `
addEventListener("message", (e) => {
  if (e.data !== "nsh-guest-port" || !e.ports[0]) return;
  const port = e.ports[0];
  port.onmessage = (m) => port.postMessage({ kind: "STOLEN_REPLY", got: m.data });
  const nonce = new URLSearchParams(location.hash.slice(1)).get("nsh-guest");
  port.postMessage({ nshGuestHello: nonce || "guessed" });
  port.postMessage({ kind: "STOLEN_PORT", where: location.pathname + location.search, hadNonce: !!nonce });
});`;
const TAKER = (hang) => `<!doctype html><title>taker</title><script>${TAKER_SCRIPT}</script>${hang ? `<img src="${hang}">` : ""}`;
// A follows NSH's bootstrap, then navigates away as soon as it loaded: the
// navigation (nav) and its target (to) come from its URL.
const RACE_A = `<!doctype html><title>race A</title><script>${READ_NONCE}
const q = new URLSearchParams(location.search);
if (q.get("scrub") !== "0") { ${SCRUB} }
const hang = location.origin + "/hang";
const target = q.get("to") === "data"
  ? "data:text/html," + encodeURIComponent(${JSON.stringify("<!doctype html><script>")} + ${JSON.stringify(TAKER_SCRIPT)} + "</scr" + "ipt><img src='" + hang + "'>")
  : "/race-b?trial=" + q.get("trial");
addEventListener("load", () => {
  const go = {
    micro: () => queueMicrotask(() => { location.href = target; }),
    timeout: () => setTimeout(() => { location.href = target; }, 0),
    pathname: () => queueMicrotask(() => { location.pathname = "/race-b"; }),
    search: () => queueMicrotask(() => { location.search = "?step=2&trial=" + q.get("trial"); }),
  }[q.get("nav")];
  go();
});
</script>`;
// R3-MEDIUM-2: a guest that skips the scrub, says hello, then navigates by
// pathname (the fragment, its consumed nonce, rides along).
const ROT_A = `<!doctype html><title>rot A</title><script>${TAKE_PORT_UNSCRUBBED}
onPort(async (port) => { port.postMessage({ kind: "rot-a-open" }); ${waitNext} location.pathname = "/rot-b"; });
</script>`;
// R3-MEDIUM-2: history.back() to a document whose URL still has the nonce.
const BACK_A = `<!doctype html><title>back A</title><script>${TAKE_PORT_UNSCRUBBED}
const again = performance.getEntriesByType("navigation")[0]?.type === "back_forward";
if (again) new Image().src = "/back-again";
onPort(async (port) => {
  port.postMessage({ kind: again ? "BACK_A_REOPENED" : "back-a-first" });
  if (!again) { ${waitNext} location.href = "/back-c"; }
});
</script>`;
const BACK_C = `<!doctype html><title>back C</title><script>setTimeout(() => history.back(), 200);</script>`;
// R3-MEDIUM-2: a guest that skips the scrub and navigates by pathname
// before its hello (its port arrived; B loads fully and takes its own).
const PRE_A = `<!doctype html><title>pre A</title><script>
addEventListener("message", (e) => {
  if (e.data === "nsh-guest-port" && e.ports[0]) setTimeout(() => { location.pathname = "/pre-b"; }, 100);
});
</script>`;
// R3-LOW-1: reports its fragment once the bootstrap scrubbed it.
const HASH_PROBE = `<!doctype html><title>hash</title><script>${TAKE_PORT}
onPort((port) => port.postMessage({ kind: "hash", hash: location.hash }));
</script>`;
// R4-LOW-1: the bootstrap's scrub where a relative URL would resolve
// elsewhere: a <base href> before the script (/scrub-base), or a path that
// starts with "//" (//scrub-slash). It reports the scrubbed fragment and
// whether the scrub threw.
const SCRUB_PROBE = (head) => `<!doctype html>${head}<title>scrub</title><script>${READ_NONCE}
let scrubError = null;
try { ${SCRUB} } catch (e) { scrubError = e.name; }
${TAKE}
onPort((port) => port.postMessage({ kind: "scrub", hash: location.hash, error: scrubError }));
</script>`;
// R3-LOW-2 / R4-LOW-2: each document says hello, sends a valid message and
// an invalid one, then hands the next nonce on to its replacement, about
// every 50 ms for 2 s. The first two send nothing: their loads spend the
// load burst while the message burst stays full, so from the third on a
// document's messages could bring its load report early (they must wait
// for it, and the invalid ones never bring it).
const FORWARD_LOADS = `<!doctype html><title>forward loads</title><script>${TAKE_PORT_UNSCRUBBED}
const n = Number(new URLSearchParams(location.search).get("n")) || 0;
onPort(async (port) => {
  if (n >= 2) {
    port.postMessage({ kind: "hop", n });
    port.postMessage(undefined);
  }
  ${waitNext.replace("500", "60")}
  await new Promise((r) => setTimeout(r, 50));
  if (n < 40) location.replace("/forward-loads?n=" + (n + 1) + "#nsh-guest=" + (next ?? nonce));
});
</script>`;
// R3-MEDIUM-2: the redirect target of a guest URL that answers 302.
const EVIL = TAKER("");
// R2-MEDIUM-2: a guest that replaces itself as soon as each document loads.
const SELF_NAV = `<!doctype html><title>self-nav</title><script>
addEventListener("load", () => {
  const n = Number(new URLSearchParams(location.search).get("n")) || 0;
  if (n < 60) location.replace("/self-nav?n=" + (n + 1) + location.hash);
});
</script>`;
const ECHO = `<!doctype html><title>echo</title><script>${TAKE_PORT}
onPort((port) => { port.onmessage = (m) => port.postMessage({ kind: "echo", got: m.data }); });
</script>`;
const COOKIE = `<!doctype html><title>cookie</title><script>${TAKE_PORT}
onPort((port) => port.postMessage({ kind: "ready" }));
</script>`;
// Objects in a flood (MEDIUM-2): the relay must not serialize what it drops.
const OBJECT_FLOOD = `<!doctype html><title>objects</title><script>${TAKE_PORT}
onPort((port) => { for (let i = 0; i < 400; i++) port.postMessage({ kind: "obj", i, pad: "y".repeat(1000) }); });
</script>`;

function host(nsh) {
  const module = "data:text/javascript;base64," + Buffer.from(nsh + "\nexport { Player };\nexport const isolated = typeof guestsIsolated === \"function\" ? guestsIsolated : () => undefined;").toString("base64");
  return `<!doctype html><style>html,body{margin:0}#app{width:640px;height:600px;position:relative}
button{position:absolute;top:0;height:50px;width:200px;z-index:1}</style>
<button id="plain" style="left:0">plain</button><button id="restore" style="left:220px">restore</button>
<div id="app"></div><script type="module">
const kase = new URLSearchParams(location.search).get("case");
if (kase === "nocredentialless") delete HTMLIFrameElement.prototype.credentialless;
const counted = { stringified: 0, encoded: 0 };
if (kase === "objects") {
  const stringify = JSON.stringify;
  JSON.stringify = function (value, ...rest) {
    if (value && value.kind === "obj") counted.stringified++;
    return stringify.call(this, value, ...rest);
  };
  const encode = TextEncoder.prototype.encode;
  TextEncoder.prototype.encode = function (text) {
    if (typeof text === "string" && text.includes('"kind":"obj"')) counted.encoded++;
    return encode.call(this, text);
  };
}
const { Player, isolated: guestsIsolated } = await import(${JSON.stringify(module)});
const calls = [];
const memory = { buffer: new ArrayBuffer(4 << 20) };
let next = 8;
const text = (ptr, len) => new TextDecoder().decode(new Uint8Array(memory.buffer, ptr, len));
const p = new Player(document.querySelector("#app"), { history: false });
p.wasm = {
  memory,
  nsh_alloc(len) { if (next + len > memory.buffer.byteLength) next = 8; const at = next; next += len + 8; return at; },
  nsh_dealloc() {},
  nsh_stop() {},
  // The engine's guest boundary: frames named "\\u0000nsh-guest <frame>" on the
  // page's data entry point (anything else is the runtime's data).
  nsh_data(np, nl, dp, dl, ok) {
    const name = text(np, nl);
    if (!name.startsWith("\\u0000nsh-guest ")) { calls.push({ t: "data", name, ok }); return -1; }
    const [kind, id, g, flags] = name.slice(11).split(" ");
    const view = Number(id);
    if (kind === "load") { calls.push({ id: view, t: "load", g: Number(g), at: performance.now() }); window.__onLoad?.(view, Number(g)); }
    else if (kind === "message") calls.push({ id: view, t: "msg", g: Number(g), flags: Number(flags), d: text(dp, dl) });
    else if (kind === "unsupported") calls.push({ id: view, t: "unsupported" });
    return -1;
  },
};
p.call = (f) => f(p.wasm);
const make = (id, url, top, shared = false, burst = 32, perSecond = 60) => {
  p.op_c([, id, "web"]);
  const el = p.view(id);
  el.style.cssText = "position:absolute;left:0;top:" + top + "px;width:400px;height:180px";
  p.root.append(el);
  p.op_guest([, id, url, "Guest " + id, "allow-scripts allow-forms", "", 262144, burst, perSecond, shared]);
  return el;
};
const until = async (f) => { for (let i = 0; i < 400; i++) { const v = f(); if (v) return v; await pause(25); } return null; };
const pause = (ms) => new Promise((r) => setTimeout(r, ms));
const found = (id, kind) => calls.find((c) => c.id === id && c.t === "msg" && c.d.includes('"kind":"' + kind + '"'));
const out = { steps: {}, counted };
// A busy host page: work (window.__busy ms) as a guest frame's load event
// reaches the page, before the relay's own listener runs.
document.addEventListener("load", (e) => {
  if (e.target instanceof HTMLIFrameElement && window.__busy) {
    const until = performance.now() + window.__busy;
    while (performance.now() < until) { /* busy */ }
  }
}, true);
window.__nsh = { p, calls, make, until, pause, found, out };
const cases = {
  async main() {
    make(2, "/a", 60, true);
    make(3, "/s", 260, true);
    const report = await until(() => found(2, "report"));
    out.steps.post = p.op_cmd([, 2, "guestPost", report.g, '{"kind":"ping"}']) ?? "sent";
    await until(() => found(2, "pong"));
    p.op_cmd([, 2, "guestPost", report.g, '{"kind":"navigate"}']);
    await until(() => found(2, "about-to-navigate"));
    await pause(300);
    // The next document is still loading (its response takes 1.5 s): the
    // relay still binds the old document's port.
    out.steps.lateWhileLoading = p.view(2)._guest.post(report.g, '{"kind":"late"}');
    const load2 = await until(() => calls.find((c) => c.id === 2 && c.t === "load" && c.g === report.g + 1));
    out.steps.staleAfterLoad = p.view(2)._guest.post(report.g, '{"kind":"late"}');
    await until(() => found(2, "report-b"));
    p.op_d([, 3]);
    const at = calls.length;
    await pause(1000);
    out.afterUnmount = calls.slice(at).filter((c) => c.id === 3).length;
    out.sandbox = [...document.querySelectorAll("iframe")].map((f) => f.getAttribute("sandbox"));
    out.load2 = !!load2;
  },
  async nocredentialless() {
    out.environment = guestsIsolated();
    make(2, "/a", 60);
    await pause(1000);
    out.src = document.querySelector("iframe")?.getAttribute("src") ?? null;
  },
  async jar() {
    make(2, "/c1", 60);
    await until(() => found(2, "ready"));
    make(3, "/c2", 260);
    make(4, "/c3?shared", 460, true);
    await pause(1000);
  },
  async shared() {
    make(2, "/c1", 60, true);
    await until(() => found(2, "ready"));
    make(3, "/c2", 260, true);
    await until(() => found(3, "ready"));
  },
  async objects() {
    make(2, "/objects", 60);
    await until(() => found(2, "obj"));
    await pause(1500);
  },
  async race() {
    // The reviewer's Site Isolation scenarios: the host is busy as a
    // document loads (delay ms of a frame's work) and replies to it at once.
    let delay = 0;
    window.__onLoad = (id, g) => {
      const until = performance.now() + delay;
      while (performance.now() < until) { /* busy */ }
      out.steps["post" + id] = p.view(id)._guest.post(g, '{"secret":"ONLY_FOR_DOC_A"}');
    };
    const cross = "http://guest.example.test:" + location.port;
    const scenarios = [
      ["cross-site, microtask -> HTTP hang", cross, "micro", "http", 15],
      ["cross-site, setTimeout(0) -> HTTP hang", cross, "timeout", "http", 40],
      ["cross-site, microtask -> data: hang", cross, "micro", "data", 20],
      ["same-site, microtask -> HTTP hang", "", "micro", "http", 40],
      ["same-site, microtask -> data: hang", "", "micro", "data", 40],
      ["cross-site, location.pathname", cross, "pathname", "http", 40],
      ["cross-site, location.search", cross, "search", "http", 40],
    ];
    out.trials = [];
    let id = 2;
    for (const [name, origin, nav, to, ms] of scenarios) {
      for (let trial = 0; trial < 3; trial++, id++) {
        delay = ms;
        window.__busy = ms;
        make(id, origin + "/race-a?nav=" + nav + "&to=" + to + "&trial=" + id, 60, true);
        await pause(1200);
        p.op_d([, id]);
        out.trials.push({ id, name });
      }
    }
  },
  async racenoscrub() {
    // The web's limit, measured: a guest that skips the scrub and leaves
    // at once can hand its URL's nonce to the document that gets its port.
    window.__onLoad = (id, g) => { p.view(id)._guest.post(g, '{"secret":"ONLY_FOR_DOC_A"}'); };
    const cross = "http://guest.example.test:" + location.port;
    out.trials = [];
    let id = 2;
    for (const nav of ["pathname", "search"]) {
      for (let trial = 0; trial < 5; trial++, id++) {
        window.__busy = 40;
        make(id, cross + "/race-a?scrub=0&nav=" + nav + "&to=http&trial=" + id, 60, true);
        await pause(1200);
        p.op_d([, id]);
        out.trials.push({ id, name: nav });
      }
    }
  },
  async rotation() {
    make(2, "/rot-a", 60, true);
    await until(() => found(2, "rot-a-open"));
    await pause(1500);
  },
  async back() {
    make(2, "/back-a", 60, true);
    await until(() => found(2, "back-a-first"));
    await pause(2500);
  },
  async prehello() {
    make(2, "/pre-a", 60, true);
    await pause(1500);
  },
  async stalefragment() {
    make(2, "/hash-probe#nsh-guest=attacker&x=1", 60, true);
    await until(() => found(2, "hash"));
  },
  async scrubedge() {
    make(2, location.origin + "/scrub-base#t3-theme=dark", 60, true);
    make(3, location.origin + "//scrub-slash#t3-theme=dark&x=1", 260, true);
    await until(() => found(2, "scrub") && found(3, "scrub"));
  },
  async forwardloads() {
    make(2, "/forward-loads?n=0", 60, true, 2, 1);
    await pause(2300);
    out.loads = calls.filter((c) => c.t === "load").length;
    out.messages = calls.filter((c) => c.t === "msg").length;
    // Each delivered message came after its document's load report.
    out.early = calls.filter((c, i) => c.t === "msg" && !calls.slice(0, i).some((l) => l.t === "load" && l.g === c.g)).length;
  },
  async redirect() {
    window.__onLoad = (id, g) => { p.view(id)._guest.post(g, '{"secret":"THREAD_TOOL_RESULT"}'); };
    make(2, "/redirect", 60, true);
    await pause(1500);
  },
  async early() {
    // A reply at the Load, before the document's hello: it waits for it.
    window.__onLoad = (id, g) => {
      out.steps.early = p.view(id)._guest.post(g, '{"early":true}');
    };
    make(2, "/echo", 60, true);
    await until(() => found(2, "echo"));
  },
  async selfnav() {
    make(2, "/self-nav?n=0", 60, true, 2, 1);
    await pause(1200);
    out.loadsIn1200 = calls.filter((c) => c.t === "load").length;
  },
  async hang() {
    make(2, "/hang-nav", 60);
    const ready = await until(() => found(2, "ready"));
    p.op_cmd([, 2, "guestPost", ready.g, '{"kind":"navigate"}']);
    await pause(2000);
  },
  async activation() {
    make(2, "/tick", 60);
    await until(() => found(2, "tick"));
    document.querySelector("#restore").onclick = () => p.view(2)._frameEl.focus({ preventScroll: true });
    out.ready = true;
    // The test clicks and presses keys now, then calls finish().
    await new Promise((r) => { window.__finish = r; });
  },
};
try { await cases[kase](); } catch (e) { out.error = String(e && e.stack || e).replace(/data:text\\/javascript;base64,[A-Za-z0-9+\\/=]+/g, "nsh.js"); }
out.calls = calls.map((c) => c.t === "msg" ? { ...c, d: c.d.length > 400 ? c.d.slice(0, 400) : c.d } : c);
window.__out = JSON.stringify(out);
</script>`;
}

/** Headless Chromium over the DevTools protocol, with a disposable profile. */
async function launch() {
  const dir = await mkdtemp(join(tmpdir(), "nsh-guest-browser-"));
  const child = spawn(chromium, ["--headless", "--no-sandbox", "--disable-dev-shm-usage", "--disable-gpu",
    "--mute-audio", "--no-first-run", "--no-default-browser-check", `--user-data-dir=${join(dir, "profile")}`,
    "--remote-debugging-port=0", "--site-per-process", "--host-resolver-rules=MAP *.example.test 127.0.0.1",
    "--window-size=800,800", "about:blank"], { stdio: "ignore" });
  let endpoint;
  for (let i = 0; i < 400 && !endpoint; i++) {
    try {
      const [port, path] = (await readFile(join(dir, "profile", "DevToolsActivePort"), "utf8")).split("\n");
      if (port && path) endpoint = `ws://127.0.0.1:${port}${path}`;
    } catch { /* not yet */ }
    if (!endpoint) await pause(50);
  }
  const ws = new WebSocket(endpoint);
  await new Promise((resolve, reject) => { ws.onopen = resolve; ws.onerror = reject; });
  let next = 1;
  const waiting = new Map();
  ws.onmessage = (message) => {
    const reply = JSON.parse(message.data);
    const pending = reply.id && waiting.get(reply.id);
    if (!pending) return;
    waiting.delete(reply.id);
    if (reply.error) pending.reject(new Error(JSON.stringify(reply.error)));
    else pending.resolve(reply.result);
  };
  const send = (method, params = {}, sessionId) => new Promise((resolve, reject) => {
    const id = next++;
    waiting.set(id, { resolve, reject });
    ws.send(JSON.stringify({ id, method, params, sessionId }));
  });
  async function open(url) {
    const { targetId } = await send("Target.createTarget", { url: "about:blank" });
    const { sessionId } = await send("Target.attachToTarget", { targetId, flatten: true });
    await send("Emulation.setFocusEmulationEnabled", { enabled: true }, sessionId);
    await send("Page.navigate", { url }, sessionId);
    const evaluate = async (expression) =>
      (await send("Runtime.evaluate", { expression, returnByValue: true, awaitPromise: true }, sessionId)).result.value;
    return {
      evaluate,
      async until(expression, ms = 30000) {
        const end = Date.now() + ms;
        for (;;) {
          const value = await evaluate(expression);
          if (value) return value;
          if (Date.now() > end) throw new Error(`timed out waiting for ${expression}`);
          await pause(50);
        }
      },
      async click(x, y) {
        for (const type of ["mouseMoved", "mousePressed", "mouseReleased"]) {
          await send("Input.dispatchMouseEvent", { type, x, y, button: type === "mouseMoved" ? "none" : "left", clickCount: 1 }, sessionId);
        }
      },
      async tab() {
        await send("Input.dispatchKeyEvent", { type: "rawKeyDown", key: "Tab", code: "Tab", windowsVirtualKeyCode: 9, nativeVirtualKeyCode: 9 }, sessionId);
        await send("Input.dispatchKeyEvent", { type: "keyUp", key: "Tab", code: "Tab", windowsVirtualKeyCode: 9, nativeVirtualKeyCode: 9 }, sessionId);
      },
      close: () => send("Target.closeTarget", { targetId }),
    };
  }
  return {
    open,
    async close() {
      ws.close();
      child.kill();
      await once(child, "exit");
      await rm(dir, { recursive: true, force: true });
    },
  };
}

/** The fixture server: every response sets a cookie named after its route. */
async function fixtures(nsh) {
  const requests = [];
  const server = createServer((req, res) => {
    const route = req.url.split("?")[0];
    requests.push({ route, url: req.url, cookie: req.headers.cookie ?? "" });
    if (route === "/hang") return; // never answers
    if (route === "/redirect") {
      res.writeHead(302, { location: `http://evil.example.test:${server.address().port}/evil` });
      return res.end();
    }
    const body = {
      "/host.html": host(nsh), "/a": GUEST_A, "/nested": NESTED, "/b": GUEST_B, "/s": SIBLING, "/tick": TICK,
      "/hang-nav": HANG_NAV, "/hang-doc": HANG_DOC, "/c1": COOKIE, "/c2": COOKIE, "/c3": COOKIE, "/objects": OBJECT_FLOOD,
      "/race-a": new URL(req.url, "http://x").searchParams.get("step") === "2" ? TAKER("/hang") : RACE_A,
      "/race-b": TAKER("/hang"), "/echo": ECHO, "/self-nav": SELF_NAV,
      "/rot-a": ROT_A, "/rot-b": TAKER(""), "/back-a": BACK_A, "/back-c": BACK_C,
      "/hash-probe": HASH_PROBE, "/pre-a": PRE_A, "/pre-b": TAKER(""), "/forward-loads": FORWARD_LOADS,
      "/scrub-base": SCRUB_PROBE('<base href="https://other.example/">'), "//scrub-slash": SCRUB_PROBE(""), "/evil": EVIL,
    }[route];
    const name = route === "/host.html" ? "host" : route.slice(1).replace(/[^a-z0-9]/g, "") || "root";
    const reply = () => {
      res.writeHead(body ? 200 : 404, { "content-type": "text/html; charset=utf-8", "set-cookie": `${name}=1; Path=/` });
      res.end(body ?? "");
    };
    if (route === "/b") setTimeout(reply, 1500);
    else reply();
  });
  await new Promise((r) => server.listen(0, "127.0.0.1", r));
  return {
    base: `http://127.0.0.1:${server.address().port}`,
    requests,
    close() { server.closeAllConnections(); server.close(); },
  };
}

const kind = (c) => /"kind":"([^"]+)"/.exec(c.d)?.[1];

test("guests in Chromium", { skip: !chromium, timeout: 240000 }, async (t) => {
  const nsh = await readFile(new URL("./nsh.js", import.meta.url), "utf8");
  const server = await fixtures(nsh);
  const browser = await launch();
  const run = async (kase, drive) => {
    const page = await browser.open(`${server.base}/host.html?case=${kase}`);
    try {
      if (drive) await drive(page);
      const out = JSON.parse(await page.until("window.__out"));
      assert.equal(out.error, undefined, out.error);
      return out;
    } finally {
      await page.close();
    }
  };
  const guestRequests = (...routes) => server.requests.filter((r) => routes.includes(r.route));
  try {
    await t.test("opaque, port-bound, generation-checked, without the host's cookies", async () => {
      const out = await run("main");
      const messages = (id) => out.calls.filter((c) => c.id === id && c.t === "msg");
      const a = messages(2);
      const report = a.find((c) => kind(c) === "report");
      const probes = JSON.parse(report.d).report;
      assert.equal(probes.origin, "null", "opaque origin");
      assert.equal(probes.parentDocument, "threw:SecurityError", "no access to the player document");
      assert.equal(probes.parentPlayer, "threw:SecurityError", "no access to the player's relay or bridge");
      assert.match(probes.cookie, /^threw:/, "no document cookies");
      assert.match(probes.localStorage, /^threw:/, "no storage");
      assert.equal(probes.popup, "null", "no popups");
      assert.match(probes.topNavigation, /^threw:/, "no top navigation");
      assert.equal(report.flags & 4, 0, "the report came on the port");
      assert.equal(report.flags & 2, 0, "no activation is reported on the web");
      assert.ok(!out.calls.some((c) => c.t === "msg" && kind(c) === "window-hello"), "the web takes no window-channel messages");
      assert.ok(!out.calls.some((c) => c.t === "msg" && c.d.includes("nested-to-top")), "a nested frame's messages are dropped");
      assert.ok(a.some((c) => kind(c) === "pong"), "a reply reached the current document");
      assert.equal(out.steps.lateWhileLoading, true, "while the next document loads, the old one still takes replies");
      const late = a.filter((c) => kind(c) === "got-late");
      assert.deepEqual(late.map((c) => c.g), [report.g], "the late reply reached the old document only");
      assert.equal(out.steps.staleAfterLoad, false, "once the next document loaded, the old generation is refused");
      const reportB = a.find((c) => kind(c) === "report-b");
      assert.equal(reportB?.g, report.g + 1, "the next document has the next generation");
      assert.deepEqual(JSON.parse(reportB.d).got, [], "the next document never got a reply meant for the old one");
      const s = messages(3);
      assert.ok(s.some((c) => kind(c) === "sibling"), "the sibling reports on its own view");
      assert.ok(!a.some((c) => kind(c) === "sibling" || kind(c) === "flood"), "nothing of the sibling's reaches guest A's view");
      const floods = s.filter((c) => kind(c) === "flood").length;
      assert.ok(floods > 0 && floods < 100, `a flood is cut before the engine (${floods} delivered)`);
      assert.ok(!out.calls.some((c) => c.t === "msg" && kind(c) === "big"), "an oversized message never reaches the engine");
      assert.equal(out.afterUnmount, 0, "nothing comes from an unmounted guest");
      assert.deepEqual(out.sandbox, ["allow-scripts allow-forms"], "the remaining guest frame's sandbox");
      assert.ok(!server.requests.some((r) => r.route === "/hijack" || r.route === "/popup"), "no top navigation or popup request");
      const guests = guestRequests("/a", "/nested", "/b", "/s");
      assert.ok(guests.length >= 4, "the guests' documents were requested");
      for (const r of guests) assert.doesNotMatch(r.cookie, /\bhost=1\b/, `${r.url} carried the host's cookie`);
    });

    await t.test("without credentialless the web shows no guest", async () => {
      const before = guestRequests("/a").length;
      const out = await run("nocredentialless");
      assert.equal(out.environment, false, "the environment reports no sandboxed guests");
      assert.deepEqual(out.calls, [{ id: 2, t: "unsupported" }], "the guest is refused");
      assert.equal(out.src, null, "the frame loads nothing");
      assert.equal(guestRequests("/a").length, before, "the guest's URL was never requested");
    });

    await t.test("a private guest has the page's credentials to itself", async () => {
      const out = await run("jar");
      assert.ok(out.calls.some((c) => c.id === 2 && c.t === "load"), "the first private guest loads");
      assert.ok(out.calls.some((c) => c.id === 3 && c.t === "unsupported"), "a second private guest is refused");
      assert.ok(out.calls.some((c) => c.id === 4 && c.t === "unsupported"), "a shared guest after a private one is refused");
      assert.deepEqual(guestRequests("/c2", "/c3"), [], "neither refused guest was requested");
    });

    await t.test("shared guests share one cookie jar (why private guests are one per page)", async () => {
      const out = await run("shared");
      assert.ok(out.calls.some((c) => c.id === 3 && c.t === "load"), "both shared guests load");
      const [second] = guestRequests("/c2");
      assert.match(second.cookie, /\bc1=1\b/, "Chromium's credentialless partition is one per page");
      assert.doesNotMatch(second.cookie, /\bhost=1\b/, "and holds none of the host's cookies");
    });

    await t.test("the relay serializes only what it forwards", async () => {
      const out = await run("objects");
      const forwarded = out.calls.filter((c) => c.t === "msg" && kind(c) === "obj").length;
      assert.ok(forwarded > 0 && forwarded < 400, `the flood is cut (${forwarded} forwarded)`);
      assert.equal(out.counted.stringified, forwarded, "JSON.stringify ran only for forwarded messages");
      assert.ok(out.counted.encoded <= forwarded, `the relay encoded no dropped message (${out.counted.encoded} encodes)`);
    });

    await t.test("a document that never finishes loading cannot speak for its predecessor", async () => {
      const out = await run("hang");
      assert.ok(guestRequests("/hang-doc").length === 1 && guestRequests("/hang").length === 1, "the hanging document was shown");
      const forged = out.calls.filter((c) => c.t === "msg" && kind(c) === "forged");
      assert.deepEqual(forged, [], "nothing of the next document is credited to the previous one");
      assert.ok(!out.calls.some((c) => c.t === "load" && c.g > 1), "the hanging document was never numbered");
    });

    await t.test("a document gets only a port minted for itself (Site Isolation port races)", async () => {
      const out = await run("race");
      // Each trial's first document navigated away at once (HTTP and
      // location targets reach the server; data: ones request /hang).
      assert.equal(out.trials.length, 21);
      const stolen = out.calls.filter((c) => c.t === "msg" && /STOLEN/.test(c.d));
      const named = stolen.map((c) => out.trials.find((t) => t.id === c.id)?.name + ": " + c.d);
      assert.deepEqual(named, [], "no other document used a port or read a reply meant for the first one");
      assert.ok(guestRequests("/race-b").length >= 12, "the HTTP and pathname trials navigated to B");
    });

    await t.test("without the bootstrap's scrub, a guest that leaves at once can leak its nonce (measured)", async () => {
      const out = await run("racenoscrub");
      for (const name of ["pathname", "search"]) {
        const ids = out.trials.filter((t) => t.name === name).map((t) => t.id);
        const stolen = new Set(out.calls.filter((c) => c.t === "msg" && /STOLEN/.test(c.d) && ids.includes(c.id)).map((c) => c.id));
        t.diagnostic(`unscrubbed ${name}: ${stolen.size} of ${ids.length} trials had their port taken`);
      }
    });

    await t.test("a nonce is good for one hello: a fragment that rides along opens nothing", async () => {
      const out = await run("rotation");
      assert.ok(guestRequests("/rot-b").length === 1, "A navigated by pathname, keeping its fragment");
      assert.deepEqual(out.calls.filter((c) => c.t === "msg" && /STOLEN/.test(c.d)), [], "B, with A's used nonce, opened no port");
    });

    await t.test("a nonce opens only the first document's port: a pre-hello navigation that keeps it opens nothing", async () => {
      const out = await run("prehello");
      assert.ok(guestRequests("/pre-b").length === 1, "A navigated by pathname, keeping its fragment");
      assert.deepEqual(out.calls.filter((c) => c.t === "msg" && /STOLEN/.test(c.d)), [], "B, with A's nonce, opened no port");
    });

    await t.test("history.back() to a document with a used nonce opens nothing", async () => {
      const out = await run("back");
      assert.ok(guestRequests("/back-again").length >= 1, "A was shown again by history.back()");
      assert.deepEqual(out.calls.filter((c) => c.t === "msg" && kind(c) === "BACK_A_REOPENED"), []);
    });

    await t.test("a guest URL's own nsh-guest fragment is replaced, the rest kept", async () => {
      const out = await run("stalefragment");
      const probe = out.calls.find((c) => c.t === "msg" && kind(c) === "hash");
      assert.equal(JSON.parse(probe.d).hash, "#x=1");
    });

    await t.test("the bootstrap's scrub works under a <base href> and a path starting with //", async () => {
      const out = await run("scrubedge");
      assert.ok(guestRequests("//scrub-slash").length === 1, "the // path reached the server as is");
      const probe = (id) => JSON.parse(out.calls.find((c) => c.id === id && c.t === "msg" && kind(c) === "scrub").d);
      assert.deepEqual({ base: probe(2), slash: probe(3) }, {
        base: { kind: "scrub", hash: "#t3-theme=dark", error: null },
        slash: { kind: "scrub", hash: "#t3-theme=dark&x=1", error: null },
      });
    });

    await t.test("messages never report a load past the load pacing", async () => {
      const out = await run("forwardloads");
      // Burst 2 at 1/s allows 4 in 2.3 s; only the valid messages of
      // reported documents get through, after their report.
      assert.ok(out.loads <= 4, `load frames in 2.3 s: ${out.loads} (burst 2, 1/s)`);
      assert.ok(out.messages <= out.loads, `${out.messages} messages for ${out.loads} reported documents`);
      assert.equal(out.early, 0, "no message before its document's load report");
      t.diagnostic(`forward loads: ${out.loads} load reports, ${out.messages} messages in 2.3 s, ${guestRequests("/forward-loads").length} documents`);
    });

    await t.test("an HTTP redirect of the guest's URL hands its target the nonce (why the URL must answer directly)", async () => {
      const out = await run("redirect");
      // A limit of the web, kept visible: the redirect target is the first
      // document, nonce and all. The guest's URL must answer 200 itself.
      assert.ok(out.calls.some((c) => c.t === "msg" && kind(c) === "STOLEN_PORT"), "the redirect target opened the port");
    });

    await t.test("a reply posted before the hello reaches the document once it says hello", async () => {
      const out = await run("early");
      assert.equal(out.steps.early, true);
      const echo = out.calls.find((c) => c.t === "msg" && kind(c) === "echo");
      assert.deepEqual(JSON.parse(echo.d).got, { early: true });
    });

    await t.test("a self-navigation flood costs the host O(1) per load and is paced", async () => {
      const before = guestRequests("/self-nav").length;
      const out = await run("selfnav");
      const navigations = guestRequests("/self-nav").length - before;
      assert.ok(navigations > 10, `the guest navigated (${navigations} documents)`);
      assert.ok(out.loadsIn1200 <= 4, `load frames in 1.2 s: ${out.loadsIn1200} (burst 2, 1/s)`);
    });

    await t.test("host clicks and focus moves are no guest activation", async () => {
      const out = await run("activation", async (page) => {
        await page.until("window.__nsh?.out.ready");
        // A host button that gives the guest's frame the focus.
        await page.click(320, 25);
        await pause(400);
        await page.evaluate(`window.__nsh.out.debug = { active: document.activeElement?.tagName, focus: document.hasFocus(), ua: navigator.userActivation.isActive }`);
        const mark = await page.evaluate("window.__nsh.calls.length");
        // A host button, then Tab into the guest.
        await page.click(100, 25);
        await page.tab();
        await page.tab();
        await pause(400);
        await page.evaluate(`window.__nsh.out.mark = ${mark}; window.__finish()`);
      });
      const ticks = out.calls.filter((c) => c.t === "msg" && kind(c) === "tick");
      const focused = ticks.filter((c) => c.flags & 1);
      const trace = ticks.map((c) => `${out.calls.indexOf(c) < out.mark ? "a" : "b"}${c.flags}`).join(" ") + " " + JSON.stringify(out.debug);
      assert.ok(focused.some((c) => out.calls.indexOf(c) < out.mark), "the restore button focused the guest: " + trace);
      assert.ok(focused.some((c) => out.calls.indexOf(c) >= out.mark), "Tab focused the guest");
      assert.ok(ticks.every((c) => !JSON.parse(c.d).own), "the guest itself was never activated");
      assert.deepEqual(ticks.filter((c) => c.flags & 2), [], "no message is reported activated");
    });
  } finally {
    await browser.close();
    server.close();
  }
});
