/* NSH's guest relay (`nsh_core::guest::RELAY_SCRIPT`): the trusted code of a
 * sandboxed guest's outer document. The web runtime runs it in the player
 * page; WebKitGTK in an isolated script world of the outer document, where
 * the guest's scripts cannot reach it.
 *
 * nshGuestRelay(frame, config, host) loads config.url in `frame` (an
 * iframe the caller placed) as an opaque sandboxed guest and returns
 * { post(generation, json), document(generation, id), stop() }.
 *
 * config: { url, title, sandbox, allow, maxBytes, burst, perSecond,
 *           hostDocuments, credentialless }
 * host.send(message) gets plain objects:
 *   { t: "load", g }                          a guest document loaded
 *   { t: "msg", g, d, f, a, c }               a message: generation, JSON
 *                                             text, focused, activated
 *                                             (null: not measured),
 *                                             "port" | "window"
 * It throws, before loading anything, when config.credentialless asks
 * for a `credentialless` frame the engine does not have.
 *
 * Documents and their ports:
 * - Without hostDocuments (the web) the relay runs in the app's page. It
 *   numbers guest documents as they load and gives each one a MessagePort
 *   of its own: it posts "nsh-guest-port" with the port to the guest's
 *   window. Only port messages are taken: a window message names no
 *   document (every document of the frame shares its window), so a
 *   document that never finishes loading could speak for the one before.
 *   No activation is reported: the page's activation is the app's too.
 * - With hostDocuments (WebKitGTK) the relay runs in NSH's own outer
 *   document. A script of NSH's in the guest document's own isolated
 *   world owns the guest's port and talks to the host directly; it hands
 *   the relay a reply port tagged with a random document id, and the host
 *   binds that id to a generation (document(generation, id); a null id
 *   for a document that gets no port). Replies go only to the bound port.
 *   Window messages are taken with the generation the host last bound:
 *   the host numbers a document before any script of the page runs.
 * Either way a port belongs to one document: a reply never reaches the
 * document that replaced it.
 */
function nshGuestRelay(frame, config, host) {
  "use strict";
  // The natives used later, taken before anything else runs.
  const encoder = new TextEncoder();
  const encode = TextEncoder.prototype.encode;
  const stringify = JSON.stringify;
  const parse = JSON.parse;
  const hasFocus = Document.prototype.hasFocus;
  const activeElement = Object.getOwnPropertyDescriptor(Document.prototype, "activeElement").get;
  const userActivation = Object.getOwnPropertyDescriptor(Navigator.prototype, "userActivation")?.get;
  const isActive = typeof UserActivation === "function"
    ? Object.getOwnPropertyDescriptor(UserActivation.prototype, "isActive")?.get
    : undefined;
  const now = performance.now.bind(performance);
  // Lone surrogates: text no engine carries intact.
  const malformed = /\p{Cs}/u;
  let generation = 0;
  let port = null;
  let stopped = false;
  let credit = config.burst;
  let last = now();
  // hostDocuments: reply ports offered by guest documents, by id, until the
  // host names the current one (a few at most).
  const offered = new Map();
  let wanted = null;

  frame.setAttribute("sandbox", config.sandbox);
  if (config.allow) frame.setAttribute("allow", config.allow);
  else frame.removeAttribute("allow");
  frame.removeAttribute("srcdoc");
  frame.title = config.title || "";
  frame.referrerPolicy = "no-referrer";
  if (config.credentialless) {
    // Reflected only where the engine has it: no cookies or storage of the
    // app's in the guest.
    frame.setAttribute("credentialless", "");
    if (frame.credentialless !== true) throw new Error("no credentialless frames");
  }

  // The guest's frame has the focus. Where the outer document is NSH's
  // alone (hostDocuments), its transient activation comes only from the
  // guest (a real click or key in it propagates up); in the app's page the
  // app's own clicks set it too, so none is reported there.
  function measure() {
    const focused = hasFocus.call(document) && activeElement.call(document) === frame;
    if (!config.hostDocuments) return [focused, null];
    const activation = userActivation?.call(navigator);
    return [focused, focused && activation != null && isActive?.call(activation) === true];
  }

  // A token, if the guest has one: taken before anything else is done
  // with a message (the host checks again before queueing or parsing).
  function take() {
    const at = now();
    credit = Math.min(config.burst, credit + (Math.max(0, at - last) * config.perSecond) / 1000);
    last = at;
    if (credit < 1) return false;
    credit -= 1;
    return true;
  }

  // Within the cap: UTF-16 length bounds the UTF-8 one from below and, at
  // three bytes a unit, from above; encode only in between.
  function fits(text) {
    if (text.length > config.maxBytes) return false;
    if (text.length * 3 <= config.maxBytes) return true;
    return encode.call(encoder, text).length <= config.maxBytes;
  }

  function forward(g, data, channel) {
    if (stopped || !g || !take()) return;
    let text = data;
    if (typeof data === "string") {
      if (data.length > config.maxBytes) return;
    } else {
      try {
        text = stringify(data);
      } catch {
        return;
      }
    }
    if (typeof text !== "string" || !fits(text) || malformed.test(text)) return;
    const [focused, activated] = measure();
    host.send({ t: "msg", g, d: text, f: focused, a: activated, c: channel });
  }

  function bind(g, own) {
    port?.close();
    port = own;
    generation = g;
  }

  if (!config.hostDocuments) {
    frame.addEventListener("load", () => {
      if (stopped) return;
      const channel = new MessageChannel();
      const own = channel.port1;
      const g = generation + 1;
      bind(g, own);
      own.onmessage = (event) => {
        if (port === own) forward(g, event.data, "port");
      };
      host.send({ t: "load", g });
      frame.contentWindow?.postMessage("nsh-guest-port", "*", [channel.port2]);
    });
  }

  function onMessage(event) {
    if (stopped || event.source !== frame.contentWindow || event.origin !== "null") return;
    const data = event.data;
    if (config.hostDocuments && data && typeof data.nshGuestDocument === "string" && event.ports[0]) {
      // A document's reply port. Its id is known only to NSH's script in
      // that document's isolated world and to the host; a forged offer is
      // never named by the host.
      const id = data.nshGuestDocument;
      if (wanted && wanted.id === id) {
        bind(wanted.g, event.ports[0]);
        wanted = null;
      } else {
        offered.set(id, event.ports[0]);
        while (offered.size > 4) {
          const [oldest, stale] = offered.entries().next().value;
          stale.close();
          offered.delete(oldest);
        }
      }
      return;
    }
    if (!generation) return;
    forward(generation, data, "window");
  }
  // The web takes port messages only (see above).
  if (config.hostDocuments) addEventListener("message", onMessage);

  frame.src = config.url;

  return {
    post(g, json) {
      if (stopped || !port || g !== generation) return false;
      let message;
      try {
        message = parse(json);
      } catch {
        return false;
      }
      port.postMessage(message);
      return true;
    },
    document(g, id) {
      if (stopped || !(g > generation)) return;
      // The previous document's port closes now, whether or not this one's
      // port has arrived yet.
      port?.close();
      port = null;
      generation = g;
      wanted = null;
      if (id === null) return;
      const offer = offered.get(id);
      if (offer) {
        offered.delete(id);
        bind(g, offer);
      } else {
        wanted = { g, id };
      }
    },
    stop() {
      if (stopped) return;
      stopped = true;
      port?.close();
      port = null;
      for (const stale of offered.values()) stale.close();
      offered.clear();
      if (config.hostDocuments) removeEventListener("message", onMessage);
      frame.removeAttribute("src");
      frame.remove();
    },
  };
}
