// Sandboxed guests (`nsh_core::guest`) in a real browser: nsh.js's relay
// (`op_guest`) in headless Chromium, with a fake engine recording what
// reaches nsh.wasm's guest boundary. Fixtures come from a loopback server
// of this test (the host page shares their origin, so only the sandbox
// keeps them apart). `node --test crates/nsh-platform-web/web/guest-browser.test.mjs`
// (`CHROME` names the browser; skipped without one).

import assert from "node:assert/strict";
import { execFile, execFileSync } from "node:child_process";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { promisify } from "node:util";

const chromium = [process.env.CHROME, "chromium", "chromium-browser", "google-chrome"].filter(Boolean).find((name) => {
  try { execFileSync(name, ["--version"], { stdio: "ignore" }); return true; } catch { return false; }
});

const GUEST_A = `<!doctype html><meta charset="utf-8"><title>guest A</title>
<iframe id="n" src="/nested"></iframe>
<script>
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
let port;
addEventListener("message", (e) => {
  if (e.data === "nsh-guest-port" && e.ports[0] && !port) {
    port = e.ports[0];
    port.onmessage = (m) => {
      if (m.data.kind === "ping") port.postMessage({ kind: "pong" });
      if (m.data.kind === "navigate") { port.postMessage({ kind: "about-to-navigate" }); location.href = "/b?slow=1"; }
      if (m.data.kind === "late") port.postMessage({ kind: "got-late" });
    };
    port.postMessage({ kind: "report", report });
    parent.postMessage(JSON.stringify({ kind: "window-hello" }), "*");
  }
});
</script>`;
const NESTED = `<!doctype html><script>
top.postMessage(JSON.stringify({ kind: "nested-to-top" }), "*");
parent.parent.postMessage(JSON.stringify({ kind: "nested-to-top-2" }), "*");
</script>`;
const GUEST_B = `<!doctype html><title>guest B</title><script>
const got = [];
addEventListener("message", (e) => {
  if (e.data !== "nsh-guest-port" || !e.ports[0]) return;
  const port = e.ports[0];
  port.onmessage = (m) => got.push(m.data);
  setTimeout(() => port.postMessage({ kind: "report-b", got }), 400);
});
</script>`;
const SIBLING = `<!doctype html><title>sibling</title><script>
addEventListener("message", (e) => {
  if (e.data !== "nsh-guest-port" || !e.ports[0]) return;
  const port = e.ports[0];
  port.postMessage({ kind: "sibling" });
  for (let i = 0; i < 100; i++) port.postMessage({ kind: "flood", i });
  port.postMessage({ kind: "big", pad: "x".repeat(300 * 1024) });
  setInterval(() => port.postMessage({ kind: "tick" }), 300);
});
</script>`;

function host(nsh) {
  return `<!doctype html><style>html,body{margin:0}#app{width:640px;height:480px}</style>
<div id="app"></div><pre id="result"></pre><script type="module">
import { Player } from ${JSON.stringify("data:text/javascript;base64," + Buffer.from(nsh + "\nexport { Player };").toString("base64"))};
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
  nsh_guest_load(id, g) { calls.push({ id, t: "load", g }); return -1; },
  nsh_guest_message(id, g, flags, ptr, len) { calls.push({ id, t: "msg", g, flags, d: text(ptr, len) }); return -1; },
};
p.call = (f) => f(p.wasm);
const make = (id, url, top) => {
  p.op_c([, id, "web"]);
  const el = p.view(id);
  el.style.cssText = "position:absolute;left:0;top:" + top + "px;width:400px;height:180px";
  p.root.append(el);
  p.op_guest([, id, url, "Guest " + id, "allow-scripts allow-forms", "", 262144, 32, 60]);
  return el;
};
const pause = (ms) => new Promise((r) => setTimeout(r, ms));
const until = async (f) => { for (let i = 0; i < 400; i++) { const v = f(); if (v) return v; await pause(25); } return null; };
const found = (id, kind) => calls.find((c) => c.id === id && c.t === "msg" && c.d.includes('"kind":"' + kind + '"'));
const out = { steps: {} };
try {
  make(2, "/a", 0);
  make(3, "/s", 200);
  const report = await until(() => found(2, "report"));
  out.steps.post = p.op_cmd([, 2, "guestPost", report.g, '{"kind":"ping"}']) ?? "sent";
  await until(() => found(2, "pong"));
  p.op_cmd([, 2, "guestPost", report.g, '{"kind":"navigate"}']);
  await until(() => found(2, "about-to-navigate"));
  await pause(300);
  // While the next document loads: the relay still binds the old port.
  out.steps.lateWhileLoading = p.view(2)._guest.post(report.g, '{"kind":"late"}');
  const load2 = await until(() => calls.find((c) => c.id === 2 && c.t === "load" && c.g === report.g + 1));
  out.steps.staleAfterLoad = p.view(2)._guest.post(report.g, '{"kind":"late"}');
  await until(() => found(2, "report-b"));
  p.op_d([, 3]);
  const at = calls.length;
  await pause(1000);
  out.afterUnmount = calls.slice(at).filter((c) => c.id === 3).length;
  out.frames = document.querySelectorAll("iframe").length;
  out.sandbox = [...document.querySelectorAll("iframe")].map((f) => f.getAttribute("sandbox"));
  out.load2 = !!load2;
} catch (e) { out.error = String(e && e.stack || e); }
out.calls = calls.map((c) => c.t === "msg" ? { ...c, d: c.d.length > 400 ? c.d.slice(0, 400) : c.d } : c);
document.querySelector("#result").textContent = btoa(unescape(encodeURIComponent(JSON.stringify(out))));
</script>`;
}

test("guests are opaque, port-bound and generation-checked in Chromium", { skip: !chromium, timeout: 120000 }, async () => {
  const nsh = await readFile(new URL("./nsh.js", import.meta.url), "utf8");
  const requests = [];
  const server = createServer((req, res) => {
    requests.push([req.url, req.headers.cookie ?? null]);
    const route = req.url.split("?")[0];
    const body = { "/host.html": host(nsh), "/a": GUEST_A, "/nested": NESTED, "/b": GUEST_B, "/s": SIBLING }[route];
    const reply = () => {
      res.writeHead(body ? 200 : 404, { "content-type": "text/html; charset=utf-8", "set-cookie": "session=fixture; Path=/" });
      res.end(body ?? "");
    };
    if (route === "/b") setTimeout(reply, 1500);
    else reply();
  });
  await new Promise((r) => server.listen(0, "127.0.0.1", r));
  const base = `http://127.0.0.1:${server.address().port}`;
  const dir = await mkdtemp(join(tmpdir(), "nsh-guest-browser-"));
  try {
    const { stdout } = await promisify(execFile)(chromium, ["--headless", "--no-sandbox", "--disable-dev-shm-usage",
      "--disable-gpu", "--mute-audio", "--no-first-run", `--user-data-dir=${join(dir, "profile")}`,
      "--virtual-time-budget=30000", "--dump-dom", `${base}/host.html`], { timeout: 90000, maxBuffer: 1 << 26 });
    const encoded = /<pre id="result">([^<]*)<\/pre>/.exec(stdout)?.[1];
    assert.ok(encoded, "the host page wrote its result");
    const out = JSON.parse(Buffer.from(encoded, "base64").toString("utf8"));
    assert.equal(out.error, undefined, out.error);
    const messages = (id) => out.calls.filter((c) => c.id === id && c.t === "msg");
    const kind = (c) => /"kind":"([^"]+)"/.exec(c.d)?.[1];
    const a = messages(2);
    const report = a.find((c) => kind(c) === "report");
    const probes = JSON.parse(report.d).report;
    assert.equal(probes.origin, "null", "opaque origin");
    assert.equal(probes.parentDocument, "threw:SecurityError", "no access to the player document");
    assert.equal(probes.parentPlayer, "threw:SecurityError", "no access to the player's relay or bridge");
    assert.match(probes.cookie, /^threw:/, "no cookies");
    assert.match(probes.localStorage, /^threw:/, "no storage");
    assert.equal(probes.popup, "null", "no popups");
    assert.match(probes.topNavigation, /^threw:/, "no top navigation");
    assert.equal(report.flags & 4, 0, "the report came on the port");
    assert.equal(report.flags & 2, 0, "a synthetic click is no activation");
    const hello = a.find((c) => kind(c) === "window-hello");
    assert.equal(hello?.flags & 4, 4, "the guest's own window channel is accepted");
    assert.ok(!out.calls.some((c) => c.t === "msg" && c.d.includes("nested-to-top")), "a nested frame's messages are dropped");
    assert.ok(a.some((c) => kind(c) === "pong"), "a reply reached the current document");
    // Whether the next document had loaded 300 ms (virtual time) later varies;
    // either way the reply may only go to the old document's port.
    assert.equal(typeof out.steps.lateWhileLoading, "boolean");
    assert.equal(out.steps.staleAfterLoad, false, "once the next document loaded, the old generation is refused");
    const reportB = a.find((c) => kind(c) === "report-b");
    assert.equal(reportB?.g, report.g + 1, "the next document has the next generation");
    assert.deepEqual(JSON.parse(reportB.d).got, [], "the next document never got a reply meant for the old one");
    assert.ok(!a.some((c) => kind(c) === "got-late" && c.g !== report.g), "no late reply crossed documents");
    const s = messages(3);
    assert.ok(s.some((c) => kind(c) === "sibling"), "the sibling reports on its own view");
    assert.ok(!a.some((c) => kind(c) === "sibling" || kind(c) === "flood"), "nothing of the sibling's reaches guest A's view");
    const floods = s.filter((c) => kind(c) === "flood").length;
    assert.ok(floods > 0 && floods < 100, `a flood is cut before the engine (${floods} delivered)`);
    assert.ok(!out.calls.some((c) => c.t === "msg" && c.d.includes('"kind":"big"')), "an oversized message never reaches the engine");
    assert.equal(out.afterUnmount, 0, "nothing comes from an unmounted guest");
    assert.deepEqual(out.sandbox, ["allow-scripts allow-forms"], "the remaining guest frame's sandbox");
    assert.ok(!requests.some(([url]) => url.startsWith("/hijack") || url.startsWith("/popup")), "no top navigation or popup request");
  } finally {
    server.close();
    await rm(dir, { recursive: true, force: true });
  }
});
