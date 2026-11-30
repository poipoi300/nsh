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

function host(nsh, plainTextPasteShortcut = false) {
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
p.op_in([, 2, { multiline: true, editable: true, placeholder: "", pasteInserts: false, plainTextPasteShortcut: ${plainTextPasteShortcut}, autoCorrect: false, autoCapitalize: "none" }, ""]);
p.op_e([, 2, ["onPaste"]]);
window.__pastes = pastes;
const warn = console.warn;
window.__warnings = [];
console.warn = (...args) => { window.__warnings.push(args.map((a) => typeof a === "string" ? a : JSON.stringify(a)).join(" ")); warn(...args); };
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
        async paste({ key = "v", code = "KeyV", shift = false, alt = false, command = "paste" } = {}) {
          key = { key, code, windowsVirtualKeyCode: 86, nativeVirtualKeyCode: 86, modifiers: 2 | (shift ? 8 : 0) | (alt ? 1 : 0) };
          await send("Input.dispatchKeyEvent", { type: "rawKeyDown", ...key, commands: [command] }, sessionId);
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
  const limits = {
    PASTE_HTML_LIMIT: ["144_004_096", limit],
    PASTE_TEXT_LIMIT: ["144_004_096", limit],
    PASTE_FILES_LIMIT: ["100", 2],
    PASTE_FILE_BYTES_LIMIT: ["83_886_080", 8],
    PASTE_URIS_LIMIT: ["10_000", 2],
    PASTE_URI_UNITS_LIMIT: ["1_048_576", 32],
  };
  let out = nsh;
  for (const [name, [real, small]] of Object.entries(limits)) {
    const line = `const ${name} = ${real};`;
    assert.ok(out.includes(line), `nsh.js declares ${line}`);
    out = out.replace(line, `const ${name} = ${small};`);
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

// The limits, scaled down in a copy of nsh.js (16 code units a flavor, 2
// files of 8 bytes, 2 URLs of 32 code units): what is past them is left out
// in the page and reported (`dropped`, a console warning), the rest crosses.
test("what a paste holds past its limits is left out before it crosses, and reported", { skip: !chromium }, async () => {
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
    assert.deepEqual(await at(1), {
      textBytes: 4, htmlBytes: 0, files: [], uris: [], text: "kept", html: "",
      dropped: { text: false, html: true, files: 0, uris: 0 },
    });
    assert.equal(await page.evaluate("window.__warnings.length"), 1);
    assert.match(await page.evaluate("window.__warnings[0]"), /left out:.*"html":true/);
    await paste("kept", sixteen.slice(1));
    assert.deepEqual([(await at(2)).text, (await at(2)).html], ["kept", sixteen.slice(1)]);
    // Code units, not bytes: 16 of "é" (32 bytes) fit, 17 do not.
    await paste("é".repeat(16), "<i>x</i>");
    assert.deepEqual([(await at(3)).text, (await at(3)).html], ["é".repeat(16), "<i>x</i>"]);
    await paste("é".repeat(17), "<i>x</i>");
    assert.deepEqual([(await at(4)).text, (await at(4)).html], ["", "<i>x</i>"]);
    assert.deepEqual((await at(4)).dropped, { text: true, html: false, files: 0, uris: 0 });
    assert.equal(await page.evaluate("window.__warnings.length"), 2);

    // Files (2 of them, 8 bytes together) and file: URLs (2 of them, 32 code
    // units together): the first that does not fit and those after it are
    // left out, by their size, before their bytes are read.
    await page.evaluate(`(() => {
      const data = new DataTransfer();
      for (const [name, size] of [["a.png", 3], ["b.png", 5], ["c.png", 1]]) {
        data.items.add(new File([new Uint8Array(size)], name, { type: "image/png" }));
      }
      data.setData("text/uri-list", "file:///a\\r\\n# comment\\nfile:///b\\nfile:///c\\nfile:///d");
      document.activeElement.dispatchEvent(new ClipboardEvent("paste", { clipboardData: data, bubbles: true, cancelable: true }));
      return true;
    })()`);
    const parts = await at(5);
    assert.deepEqual(parts.files.map((f) => [f.name, f.size]), [["a.png", 3], ["b.png", 5]]);
    assert.deepEqual(parts.uris, ["file:///a", "file:///b"]);
    assert.deepEqual(parts.dropped, { text: false, html: false, files: 1, uris: 2 });
    await page.evaluate(`(() => {
      const data = new DataTransfer();
      data.items.add(new File([new Uint8Array(9)], "big.png", { type: "image/png" }));
      data.setData("text/uri-list", "file:///" + "x".repeat(30));
      document.activeElement.dispatchEvent(new ClipboardEvent("paste", { clipboardData: data, bubbles: true, cancelable: true }));
      return true;
    })()`);
    const big = await at(6);
    assert.deepEqual([big.files, big.uris, big.dropped], [[], [], { text: false, html: false, files: 1, uris: 1 }]);
    // A lone surrogate in a URL crosses as U+FFFD: the JSON stays valid for
    // serde_json (which refuses "\\ud800"), and the paste is not lost.
    await page.evaluate(`(() => {
      const data = new DataTransfer();
      data.setData("text/uri-list", "file:///a\\uD800");
      document.activeElement.dispatchEvent(new ClipboardEvent("paste", { clipboardData: data, bubbles: true, cancelable: true }));
      return true;
    })()`);
    assert.deepEqual((await at(7)).uris, ["file:///a\uFFFD"]);

    // Files whose `size` is no count of their bytes (review round 3): a
    // page script can hand the listener any object. A size below zero is
    // past the limit, as are the files after it; bytes read past the limit
    // whatever the size said are left out before they cross. Each is
    // reported.
    const lying = (sizes) => page.evaluate(`(() => {
      const files = ${JSON.stringify(sizes)}.map(([name, real, said]) => {
        const f = new File([new Uint8Array(real).fill(7)], name, { type: "image/png" });
        Object.defineProperty(f, "size", { value: said });
        return f;
      });
      const e = new Event("paste", { bubbles: true, cancelable: true });
      Object.defineProperty(e, "clipboardData", { value: { getData: () => "", files } });
      document.activeElement.dispatchEvent(e);
      return true;
    })()`);
    const warned = () => page.evaluate("window.__warnings.length");
    let warnings = await warned();
    await lying([["neg.png", 9, -5], ["ok.png", 3, 3]]);
    const negative = await at(8);
    assert.deepEqual([negative.files, negative.textBytes + negative.htmlBytes], [[], 0]);
    assert.deepEqual(negative.dropped, { text: false, html: false, files: 2, uris: 0 });
    assert.equal(await page.evaluate("window.__pastes[7].bytes"), 0);
    assert.equal(await warned(), ++warnings);
    await lying([["small.png", 9, 0]]);
    const small = await at(9);
    assert.deepEqual([small.files, small.dropped.files], [[], 1]);
    assert.equal(await page.evaluate("window.__pastes[8].bytes"), 0);
    assert.equal(await warned(), ++warnings);
    await lying([["a.png", 3, 3], ["b.png", 6, 1], ["c.png", 1, 1]]);
    const grown = await at(10);
    assert.deepEqual(grown.files.map((f) => [f.name, f.size]), [["a.png", 3]]);
    assert.equal(grown.dropped.files, 2);
    assert.equal(await page.evaluate("window.__pastes[9].bytes"), 3);
    assert.equal(await warned(), ++warnings);
    await lying([["nan.png", 1, Number.NaN], ["str.png", 1, "1"]]);
    assert.deepEqual((await at(11)).dropped.files, 2);
    // Left out by its size alone, though its bytes would fit.
    await lying([["neg.png", 2, -5]]);
    assert.deepEqual([(await at(12)).files, (await at(12)).dropped.files], [[], 1]);
    await lying([["str.png", 1, "1"]]);
    assert.deepEqual([(await at(13)).files, (await at(13)).dropped.files], [[], 1]);
  } finally {
    await browser.close();
    server.close();
  }
});

test("a trusted paste as plain text marks only its own paste", { skip: !chromium }, async () => {
  const nsh = await readFile(new URL("./nsh.js", import.meta.url), "utf8");
  const server = createServer((req, res) => {
    res.writeHead(200, { "content-type": "text/html; charset=utf-8" });
    res.end(host(nsh, true));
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
    await page.evaluate(`(async () => {
      const text = "t".repeat(40 * 1024);
      await navigator.clipboard.write([new ClipboardItem({
        "text/plain": new Blob([text], {type: "text/plain"}),
        "text/html": new Blob(["<b>" + text + "</b>"], {type: "text/html"}),
      })]);
      window.__nativePastes = [];
      document.addEventListener("paste", e => window.__nativePastes.push([e.isTrusted, e.defaultPrevented]));
    })()`);
    const paste = async (index, shortcut) => {
      await page.paste(shortcut);
      await page.until(`window.__pastes.length === ${index + 1}`);
      const result = await page.evaluate(`(() => {
        const {plain, text, html} = window.__pastes[${index}].json;
        return [plain ?? false, text.length, html.length > 0,
          window.__nativePastes[${index}], document.activeElement.value.length];
      })()`);
      return result;
    };

    const ordinary = [false, 40 * 1024, true, [true, true], 0];
    const plain = [true, 40 * 1024, false, [true, false], 0];
    assert.deepEqual(await paste(0), ordinary);
    assert.deepEqual(await paste(1, { key: "V", shift: true, command: "pasteAndMatchStyle" }), plain);
    assert.deepEqual(await paste(2, { key: "М", shift: true, command: "pasteAndMatchStyle" }), plain);
    assert.deepEqual(await paste(3, { key: "V", code: "Period", shift: true, command: "pasteAndMatchStyle" }), plain);
    // Bépo has "/" on Shift+KeyV. Give the key a paste command in CDP
    // to check that it cannot label a paste as plain.
    assert.deepEqual(await paste(4, { key: "/", shift: true }), ordinary);

    await page.evaluate('window.addEventListener("keydown", e => e.preventDefault(), { once: true });');
    await page.paste({ key: "V", shift: true, command: "pasteAndMatchStyle" });
    assert.equal(await page.evaluate("window.__pastes.length"), 5);
    assert.deepEqual(await paste(5), ordinary);

    await page.paste({ key: "V", shift: true, command: "moveLeft" });
    assert.equal(await page.evaluate("window.__pastes.length"), 6);
    assert.deepEqual(await paste(6), ordinary);

    const layouts = [
      ["Bépo", "À", "KeyZ", false],
      ["AZERTY", "M", "Semicolon", false],
      ["Czech", "Y", "KeyZ", false],
      ["Turkish F", "Ğ", "KeyE", false],
      ["Vietnamese", "Ă", "Digit1", false],
      ["German AltGr", "‚", "KeyV", false, true],
      ["Dvorak", "K", "KeyV", false],
      ["accented Latin on KeyV", "É", "KeyV", false],
      ["Russian", "М", "KeyV", true],
      ["Greek", "Ω", "KeyV", true],
      ["Hebrew", "ה", "KeyV", true],
      ["Arabic (Macintosh)", "ك", "KeyV", true],
      ["US/Russian, Russian group", "М", "KeyV", true],
    ];
    for (const [index, [layout, key, code, usePlain, alt]] of layouts.entries()) {
      // Supply the layout's DOM key with a trusted paste command. The HTML
      // flavor distinguishes NSH's plain handling from the ordinary event.
      assert.deepEqual(await paste(index + 7, { key, code, shift: true, alt }),
        usePlain ? plain : ordinary, layout);
    }
  } finally {
    await browser.close();
    server.close();
  }
});
