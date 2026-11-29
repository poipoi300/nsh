// Pastes into an input in a real browser: nsh.js's `paste` listener in
// headless Chromium, the clipboard filled through the async Clipboard API
// and the paste a trusted one (the editing command `paste` on a key event
// over the DevTools protocol), with a fake engine recording what reaches
// nsh.wasm's `nsh_paste`. Each paste crosses once, its plain text and HTML
// together, the flavor the clipboard lacks empty.
// `node --test crates/nsh-platform-web/web/paste-browser.test.mjs`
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

function host(nsh) {
  const module = "data:text/javascript;base64," + Buffer.from(nsh + "\nexport { Player };").toString("base64");
  return `<!doctype html><meta charset="utf-8"><style>html,body{margin:0}#app{width:400px;height:200px;position:relative}</style>
<div id="app"></div><script type="module">
const { Player } = await import(${JSON.stringify(module)});
const pastes = [];
const memory = { buffer: new ArrayBuffer(4 << 20) };
let next = 8;
const bytes = (ptr, len) => new Uint8Array(memory.buffer, ptr, len).slice();
const p = new Player(document.querySelector("#app"), { history: false });
p.wasm = new Proxy({
  memory,
  nsh_alloc(len) { if (next + len > memory.buffer.byteLength) next = 8; const at = next; next += len + 8; return at; },
  nsh_dealloc() {},
  // As \`event::paste\` reads it: the JSON of sizes, then the text and
  // the HTML as UTF-8 before the files' bytes.
  nsh_paste(id, jp, jl, bp, bl) {
    const json = JSON.parse(new TextDecoder().decode(bytes(jp, jl)));
    const all = bytes(bp, bl);
    const text = new TextDecoder().decode(all.subarray(0, json.textBytes));
    const html = new TextDecoder().decode(all.subarray(json.textBytes, json.textBytes + json.htmlBytes));
    pastes.push({ id, json: { ...json, text, html }, bytes: bl - json.textBytes - json.htmlBytes, at: performance.now() });
    return -1;
  },
}, { get: (target, name) => target[name] ?? (() => -1) });
p.call = (f) => f(p.wasm);
p.op_c([, 2, "input"]);
const el = p.view(2);
el.style.cssText = "position:absolute;left:0;top:0;width:400px;height:200px";
p.root.append(el);
p.op_in([, 2, { multiline: true, editable: true, placeholder: "", pasteInserts: false, autoCorrect: false, autoCapitalize: "none" }, ""]);
p.op_e([, 2, ["onPaste"]]);
window.__pastes = pastes;
window.__ready = true;
</script>`;
}

/** Headless Chromium over the DevTools protocol, with a disposable profile. */
async function launch() {
  const dir = await mkdtemp(join(tmpdir(), "nsh-paste-browser-"));
  const child = spawn(chromium, ["--headless", "--no-sandbox", "--disable-dev-shm-usage", "--disable-gpu",
    "--mute-audio", "--no-first-run", "--no-default-browser-check", `--user-data-dir=${join(dir, "profile")}`,
    "--remote-debugging-port=0", "--window-size=800,600", "about:blank"], { stdio: "ignore" });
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
  return {
    send,
    async open(url) {
      const { targetId } = await send("Target.createTarget", { url: "about:blank" });
      const { sessionId } = await send("Target.attachToTarget", { targetId, flatten: true });
      await send("Emulation.setFocusEmulationEnabled", { enabled: true }, sessionId);
      await send("Page.navigate", { url }, sessionId);
      const evaluate = async (expression) => {
        const { result, exceptionDetails } = await send("Runtime.evaluate",
          { expression, returnByValue: true, awaitPromise: true, userGesture: true }, sessionId);
        if (exceptionDetails) throw new Error(exceptionDetails.exception?.description ?? exceptionDetails.text);
        return result.value;
      };
      return {
        evaluate,
        async until(expression, ms = 10000) {
          const end = Date.now() + ms;
          for (;;) {
            const value = await evaluate(expression);
            if (value) return value;
            if (Date.now() > end) throw new Error(`timed out waiting for ${expression}`);
            await pause(25);
          }
        },
        async click(x, y) {
          for (const type of ["mouseMoved", "mousePressed", "mouseReleased"]) {
            await send("Input.dispatchMouseEvent", { type, x, y, button: type === "mouseMoved" ? "none" : "left", clickCount: 1 }, sessionId);
          }
        },
        // Ctrl+V as the browser's own paste: a trusted `paste` event with
        // the clipboard's data.
        async paste() {
          const key = { key: "v", code: "KeyV", windowsVirtualKeyCode: 86, nativeVirtualKeyCode: 86, modifiers: 2 };
          await send("Input.dispatchKeyEvent", { type: "rawKeyDown", ...key, commands: ["paste"] }, sessionId);
          await send("Input.dispatchKeyEvent", { type: "keyUp", ...key }, sessionId);
        },
      };
    },
    async close() {
      ws.close();
      child.kill();
      await once(child, "exit");
      await rm(dir, { recursive: true, force: true });
    },
  };
}

/** nsh.js with pasted flavors limited to `limit` UTF-16 code units. */
function limited(nsh, limit) {
  let out = nsh;
  for (const name of ["PASTE_HTML_LIMIT", "PASTE_TEXT_LIMIT"]) {
    const line = `const ${name} = 144_004_096;`;
    assert.ok(out.includes(line), `nsh.js declares ${line}`);
    out = out.replace(line, `const ${name} = ${limit};`);
  }
  return out;
}

test("a paste reaches nsh_paste once with its text and HTML together", { skip: !chromium }, async () => {
  const nsh = await readFile(new URL("./nsh.js", import.meta.url), "utf8");
  const server = createServer((req, res) => {
    res.writeHead(200, { "content-type": "text/html; charset=utf-8" });
    res.end(host(nsh));
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  const origin = `http://127.0.0.1:${server.address().port}`;
  const browser = await launch();
  try {
    await browser.send("Browser.grantPermissions", { origin, permissions: ["clipboardReadWrite", "clipboardSanitizedWrite"] });
    const page = await browser.open(`${origin}/`);
    await page.until("window.__ready === true");
    await page.click(100, 100);
    await page.until("document.activeElement?.classList.contains('nsh-field')");
    const write = (flavors) => page.evaluate(`navigator.clipboard.write([new ClipboardItem(Object.fromEntries(
      Object.entries(${JSON.stringify(flavors)}).map(([type, data]) => [type, new Blob([data], { type })])))]).then(() => true)`);
    const pasted = async (count) => {
      await page.paste();
      await page.until(`window.__pastes.length >= ${count}`);
      await pause(100);
      return page.evaluate("window.__pastes");
    };
    const fragment = '<div data-t3-context-fragment="%7B%22v%22%3A1%7D"><p>see <b>@chip</b> é</p></div>';

    // Both flavors from one clipboard item: one crossing, both in it.
    await write({ "text/plain": "see @chip é", "text/html": fragment });
    let seen = await pasted(1);
    assert.equal(seen.length, 1, JSON.stringify(seen));
    assert.equal(seen[0].id, 2);
    assert.equal(seen[0].json.text, "see @chip é");
    // Chromium hands the page HTML from the clipboard as its sanitizer
    // left it (a <meta charset> before it); the fragment's attribute and
    // markup come through as written.
    assert.ok(seen[0].json.html.includes(fragment), seen[0].json.html);
    assert.deepEqual([seen[0].json.files, seen[0].json.uris, seen[0].bytes], [[], [], 0]);

    // An HTML-only paste, then a text-only one: each its own crossing, the
    // missing flavor empty, nothing of the earlier paste in the later one.
    await write({ "text/html": fragment });
    seen = await pasted(2);
    assert.equal(seen.length, 2, JSON.stringify(seen));
    assert.equal(seen[1].json.text, "");
    assert.ok(seen[1].json.html.includes(fragment), seen[1].json.html);
    await write({ "text/plain": "plain" });
    seen = await pasted(3);
    assert.equal(seen.length, 3, JSON.stringify(seen));
    assert.deepEqual([seen[2].json.text, seen[2].json.html], ["plain", ""]);

    // Quotes, backslashes and control characters cross as bytes, as written.
    const awkward = '"\\\u0001'.repeat(4) + " é";
    await write({ "text/plain": awkward, "text/html": `<p title='"'>${awkward}</p>` });
    seen = await pasted(4);
    assert.equal(seen[3].json.text, awkward);
    assert.ok(seen[3].json.html.includes(awkward), seen[3].json.html);
  } finally {
    await browser.close();
    server.close();
  }
});

// The limits, scaled down to 16 code units in a copy of nsh.js: a flavor
// past its limit is dropped in the page, the other crosses whole.
test("a pasted flavor past its limit is dropped before it crosses, the other kept", { skip: !chromium }, async () => {
  const nsh = await readFile(new URL("./nsh.js", import.meta.url), "utf8");
  const server = createServer((req, res) => {
    res.writeHead(200, { "content-type": "text/html; charset=utf-8" });
    res.end(host(limited(nsh, 16)));
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  const origin = `http://127.0.0.1:${server.address().port}`;
  const browser = await launch();
  try {
    await browser.send("Browser.grantPermissions", { origin, permissions: ["clipboardReadWrite", "clipboardSanitizedWrite"] });
    const page = await browser.open(`${origin}/`);
    await page.until("window.__ready === true");
    await page.click(100, 100);
    await page.until("document.activeElement?.classList.contains('nsh-field')");
    // Direct paste events with a DataTransfer of exact flavors (the
    // clipboard's own paste wraps HTML in more markup): the length checked
    // is the one the page reads.
    const paste = (text, html) => page.evaluate(`(() => {
      const data = new DataTransfer();
      if (${JSON.stringify(text)} !== null) data.setData("text/plain", ${JSON.stringify(text)});
      if (${JSON.stringify(html)} !== null) data.setData("text/html", ${JSON.stringify(html)});
      document.activeElement.dispatchEvent(new ClipboardEvent("paste", { clipboardData: data, bubbles: true, cancelable: true }));
      return true;
    })()`);
    const at = (n) => page.until(`window.__pastes.length >= ${n}`).then(() => page.evaluate(`window.__pastes[${n - 1}].json`));
    const sixteen = "<b>0123456789</b>"; // 17 code units
    assert.equal(sixteen.length, 17);
    await paste("kept", sixteen);
    assert.deepEqual(await at(1), { textBytes: 4, htmlBytes: 0, files: [], uris: [], text: "kept", html: "" });
    await paste("kept", sixteen.slice(1));
    assert.deepEqual([(await at(2)).text, (await at(2)).html], ["kept", sixteen.slice(1)]);
    // Code units, not bytes: 16 of "é" (32 bytes) fit, 17 do not.
    await paste("é".repeat(16), "<i>x</i>");
    assert.deepEqual([(await at(3)).text, (await at(3)).html], ["é".repeat(16), "<i>x</i>"]);
    await paste("é".repeat(17), "<i>x</i>");
    assert.deepEqual([(await at(4)).text, (await at(4)).html], ["", "<i>x</i>"]);
  } finally {
    await browser.close();
    server.close();
  }
});
