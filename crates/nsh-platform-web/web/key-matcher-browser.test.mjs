// Run with `node --test key-matcher-browser.test.mjs` (`CHROME` overrides
// the executable). `node key-matcher-browser.test.mjs --write-page PATH`
// writes the same fixture for other browser engines.
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { pathToFileURL } from "node:url";

function exercise(Player) {
  const player = new Player(document.body, { history: false });
  const composer = document.createElement("div");
  composer.contentEditable = "true";
  player.root.append(composer);
  composer.focus();
  if (document.activeElement !== composer) throw new Error("composer did not get focus");
  player.installInput();
  player.call = (f) => f(player.wasm);

  const results = [];
  function check(name, key, code, modifiers, binding, skipLookup = false) {
    const mods = (modifiers.altKey ? 2 : 0) | (modifiers.shiftKey ? 4 : 0) | 1;
    const expectedLookup = [binding.charCodeAt(0), mods, 1, 0];
    const lookups = [], commands = [];
    player.wasm = {
      nsh_key(...args) {
        lookups.push(args);
        return args.every((arg, i) => arg === expectedLookup[i]) ? 17 : -1;
      },
      nsh_key_command(id) { commands.push(id); },
    };
    const event = new KeyboardEvent("keydown", { key, code, ctrlKey: true,
      bubbles: true, cancelable: true, ...modifiers });
    composer.dispatchEvent(event);
    results.push({ name, actual: { lookups, commands, prevented: event.defaultPrevented,
      altGraph: event.getModifierState("AltGraph") },
    expected: { lookups: skipLookup ? [] : [expectedLookup], commands: skipLookup ? [] : [17],
      prevented: !skipLookup, altGraph: !!modifiers.modifierAltGraph } });
  }

  for (const [name, key, code, binding] of [
    ["AZERTY A", "a", "KeyQ", "a"],
    ["AZERTY M", "m", "Semicolon", "m"],
    ["QWERTZ Z", "z", "KeyY", "z"],
    ["Dvorak B", "b", "KeyX", "b"],
    ["Cyrillic Ф", "ф", "KeyA", "a"],
    ["US A", "a", "KeyA", "a"],
  ]) {
    check(`${name} Ctrl+Shift`, key.toUpperCase(), code, { shiftKey: true }, binding);
    check(`${name} Ctrl+Alt`, key, code, { altKey: true }, binding);
  }
  check("US Ctrl+Shift+/", "?", "Slash", { shiftKey: true }, "/");
  check("AZERTY Ctrl+Shift+1", "1", "Digit1", { shiftKey: true }, "1");
  check("Ctrl+Alt with a non-ASCII symbol", "∫", "KeyB", { altKey: true }, "b");
  check("Ctrl+Alt with a dead key", "Dead", "KeyN", { altKey: true }, "n");
  check("Ctrl+Alt+Q without AltGraph", "@", "KeyQ", { altKey: true }, "q");
  // A non-Latin letter means its physical key; an accented Latin letter
  // (Bépo à on KeyZ) keeps its own meaning and fires no Ctrl+Z.
  check("Greek Ctrl+ζ", "ζ", "KeyZ", {}, "z");
  check("Bépo Ctrl+à", "à", "KeyZ", {}, "z", true);
  // Shifted Arabic letter keys report ASCII symbols: after an Arabic letter
  // key they mean their physical letter; after a Latin one (AZERTY, where
  // Shift+KeyM types ?) they keep their own meaning.
  check("Arabic Ctrl+ر", "ر", "KeyV", {}, "v");
  check("Arabic Ctrl+Shift+V", "{", "KeyV", { shiftKey: true }, "v");
  check("Arabic Ctrl+Shift+Z", "~", "KeyZ", { shiftKey: true }, "z");
  // Named keys say nothing of the layout's script.
  check("Ctrl+Dead", "Dead", "KeyA", {}, "a", true);
  check("Ctrl+Unidentified", "Unidentified", "KeyQ", {}, "q");
  // Arabic tatweel (Shift+J) is a letter of no specific script.
  check("Arabic Ctrl+Shift+tatweel", "\u0640", "KeyJ", { shiftKey: true }, "j");
  check("Arabic Ctrl+Shift+V after named keys", "{", "KeyV", { shiftKey: true }, "v");
  // A decomposed Arabic letter (alef + hamza above) is still Arabic.
  check("Arabic Ctrl+decomposed alef with hamza", "\u0627\u0654", "KeyH", {}, "h");
  check("Arabic Ctrl+Shift+V after a decomposed letter", "{", "KeyV", { shiftKey: true }, "v");
  // A shifted Latin letter is fresh evidence of a Latin layout.
  check("AZERTY Ctrl+Shift+A", "A", "KeyQ", { shiftKey: true }, "a");
  check("AZERTY Ctrl+Shift+?", "?", "KeyM", { shiftKey: true }, "m", true);
  const apple = /mac|iphone|ipad/i.test(navigator.userAgentData?.platform ?? navigator.platform);
  const altGraph = { altKey: true, modifierAltGraph: true };
  check("AltGr+Q producing @", "@", "KeyQ", altGraph, "q", !apple);
  check("AltGr with an ASCII letter", "q", "KeyQ", altGraph, "q");
  check("AltGr with an ASCII digit", "1", "Digit1", altGraph, "1");
  // A view shortcut retains the real DOM code after the matcher resolves
  // the ASCII binding, both for a Cyrillic key and a remapped Latin key.
  for (const [key, code, passThrough, valid = true] of [
    ["М", "KeyV", false],
    ["V", "Period", true],
    ["V", "", false],
    ["V", "A".repeat(32), false],
    ["V", "A".repeat(33), false, false],
    ["V", "KeyV\ud800", false, false],
    ["V", "KeyЖ", true, false],
    ["V", "KeyV\n", false, false],
  ]) {
    const id = 2 ** 31;
    const commands = [];
    player.wasm = {
      nsh_key(key) {
        return key === "v".charCodeAt(0) ? (passThrough ? -3 - id : id) : -1;
      },
      nsh_key_command(id) { commands.push(id); },
    };
    player.event = (target, name, payload) => commands.push([target, name, payload]);
    const event = new KeyboardEvent("keydown", { key, code, ctrlKey: true,
      shiftKey: true, bubbles: true, cancelable: true });
    composer.dispatchEvent(event);
    results.push({
      name: `view shortcut ${key} / ${JSON.stringify(code)}`,
      actual: { commands, prevented: event.defaultPrevented },
      expected: {
        commands: code && valid ? [[1, "onKeyCommand", { id, code }]] : [id],
        prevented: !passThrough,
      },
    });
  }
  return results;
}

async function writePage(path) {
  const source = await readFile(new URL("./nsh.js", import.meta.url), "utf8");
  const module = "data:text/javascript;base64," + Buffer.from(source + "\nexport { Player };").toString("base64");
  await writeFile(path, `<!doctype html><meta charset="utf-8"><body><script type="module">
    import { Player } from '${module}';
    const result = (${exercise})(Player);
    document.body.dataset.result = encodeURIComponent(JSON.stringify(result));
  </script>`);
}

if (process.argv[2] === "--write-page") {
  await writePage(process.argv[3]);
} else {
  const chromium = process.env.CHROME ?? "chromium";
  let available = true;
  try { execFileSync(chromium, ["--version"], { stdio: "ignore" }); } catch { available = false; }

  test("browser shortcuts use the recorded key and let AltGr symbols through", { skip: !available }, async (t) => {
    const dir = await mkdtemp(join(tmpdir(), "nsh-key-matcher-"));
    try {
      const page = join(dir, "index.html");
      await writePage(page);
      const html = execFileSync(chromium, ["--headless", "--no-sandbox", "--disable-dev-shm-usage",
        "--disable-gpu", "--mute-audio", "--no-first-run", `--user-data-dir=${join(dir, "profile")}`,
        "--virtual-time-budget=1000", "--dump-dom", pathToFileURL(page).href],
        { encoding: "utf8", timeout: 20000 });
      const result = html.match(/<body[^>]* data-result="([^"]*)"/)?.[1];
      assert.ok(result, "browser fixture completed");
      for (const { name, actual, expected } of JSON.parse(decodeURIComponent(result))) {
        await t.test(name, () => assert.deepEqual(actual, expected));
      }
    } finally {
      await rm(dir, { recursive: true, force: true });
    }
  });
}
