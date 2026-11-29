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
 *   { t: "msg", g, d, f, a, c: "port" }       a port message (the web):
 *                                             generation, JSON text,
 *                                             focused, activated (null:
 *                                             not measured)
 *   { t: "msg", id, d, f, a, c: "window" }    a window message (WebKitGTK):
 *                                             the id of the document that
 *                                             sent it, then the same
 * It throws, before loading anything, when config.credentialless asks
 * for a `credentialless` frame the engine does not have.
 *
 * Documents and their ports:
 * - Without hostDocuments (the web) the relay runs in the app's page. It
 *   numbers guest documents as they load and gives each one a MessagePort
 *   of its own: it posts "nsh-guest-port" with the port to the guest's
 *   window before anything else is done. The web cannot tell which
 *   document of the frame a post reaches (a document that replaced the
 *   loaded one in between gets it), so a port opens only once the document
 *   holding it proves it knows the port's nonce: its first message must
 *   be { nshGuestHello: nonce }. Each nonce opens one port, the next
 *   loaded document's: the first one is in the fragment of the URL NSH
 *   loads ("#nsh-guest=<nonce>", then "&" and the URL's own fragment
 *   without any nsh-guest parameter), and each later one is the first
 *   message NSH sends on a port that opened ({ nshGuestNonce }), known
 *   only to the document that holds it, to hand to a document it
 *   navigates to. A nonce left in a URL is spent once a later document
 *   loads. Until its hello nothing a document sends is taken and replies
 *   wait (a few); another first message closes the port, and so does the
 *   next load. Loads are reported to the host paced by a bucket of the
 *   policy's burst and rate (the latest one always, perhaps later), and
 *   a document's messages only once its load was (dropped until then).
 *   Only port messages are taken: a window message names no document
 *   (every document of the frame shares its window), so a document that
 *   never finishes loading could speak for the one before.
 *   No activation is reported: the page's activation is the app's too.
 *   On WebKitGTK no nonce is given and no hello is needed.
 * - With hostDocuments (WebKitGTK) the relay runs in NSH's own outer
 *   document. A script of NSH's in the guest document's own isolated
 *   world owns the guest's port and talks to the host directly; it hands
 *   the relay a reply port tagged with a random document id, and the host
 *   binds that id to a generation (document(generation, id); a null id
 *   for a document that gets no port). Replies go only to the bound port.
 *   Window messages carry the id of the document that offered its port
 *   last: NSH's script offers it before any script of the page runs, so
 *   it names the document that sent them, whatever the host bound yet,
 *   and the host takes them only while that document is current.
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
  // hostDocuments: the document that offered its reply port last.
  let windowId = null;
  // hostDocuments: reply ports offered by guest documents, by id, until the
  // host names the current one (a few at most).
  const offered = new Map();
  let wanted = null;
  // The web: the nonce the next loaded document's port opens with, the
  // latest document's port until its hello ({ own, g, nonce, replies }),
  // and the load reports' pacing.
  const mint = () => Array.from(crypto.getRandomValues(new Uint8Array(16)), (b) => b.toString(16).padStart(2, "0")).join("");
  let issued = config.hostDocuments ? null : mint();
  let pending = null;
  const loadBurst = Math.max(1, config.burst), loadRate = Math.max(1, config.perSecond);
  let loadCredit = loadBurst, loadLast = now(), loadTimer = null, reported = 0;
  const MAX_WAITING_REPLIES = 16;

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
  // (A clock that goes back credits nothing and keeps `last`.)
  function take() {
    const at = now();
    if (at > last) {
      credit = Math.min(config.burst, credit + ((at - last) * config.perSecond) / 1000);
      last = at;
    }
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

  // A message of the port of document g (the web) or of the window of the
  // document with id `id` (WebKitGTK).
  function forward(g, id, data, channel) {
    if (stopped || !take()) return;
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
    // The host hears of a document before its first message, paced with
    // the other loads: until a load is due, its messages are dropped.
    if (!config.hostDocuments && reported < g) {
      if (!takeLoad()) return;
      reported = g;
      host.send({ t: "load", g });
    }
    const [focused, activated] = measure();
    host.send(id === null
      ? { t: "msg", g, d: text, f: focused, a: activated, c: channel }
      : { t: "msg", id, d: text, f: focused, a: activated, c: channel });
  }

  function bind(g, own) {
    port?.close();
    port = own;
    generation = g;
  }

  // A load report's token, if one is due.
  function takeLoad() {
    const at = now();
    if (at > loadLast) {
      loadCredit = Math.min(loadBurst, loadCredit + ((at - loadLast) * loadRate) / 1000);
      loadLast = at;
    }
    if (loadCredit < 1) return false;
    loadCredit -= 1;
    return true;
  }

  // Tells the host of the latest document, paced: now if the load bucket
  // has a token, else from one timer.
  function reportLoad() {
    if (stopped || reported >= generation) return;
    if (takeLoad()) {
      reported = generation;
      host.send({ t: "load", g: generation });
    } else if (loadTimer === null) {
      loadTimer = setTimeout(() => {
        loadTimer = null;
        reportLoad();
      }, Math.ceil(((1 - loadCredit) * 1000) / loadRate));
    }
  }

  if (!config.hostDocuments) {
    frame.addEventListener("load", () => {
      if (stopped) return;
      // The previous document's ports close: it is gone.
      port?.close();
      port = null;
      pending?.own.close();
      const channel = new MessageChannel();
      const own = channel.port1;
      const g = generation + 1;
      generation = g;
      // This port opens with the nonce issued last; the next one's is
      // known to nobody until this one opens.
      const state = { own, g, nonce: issued, replies: [] };
      issued = mint();
      pending = state;
      own.onmessage = (event) => {
        if (port === own) {
          forward(g, null, event.data, "port");
          return;
        }
        if (pending !== state) return;
        // The first message decides: the nonce opens the port, anything
        // else closes it.
        pending = null;
        const hello = event.data;
        if (hello !== null && typeof hello === "object" && hello.nshGuestHello === state.nonce) {
          port = own;
          // The next document's nonce first, for this one alone.
          own.postMessage({ nshGuestNonce: issued });
          for (const reply of state.replies) own.postMessage(reply);
        } else {
          own.close();
        }
      };
      // The port first: no host work between the load and its post.
      frame.contentWindow?.postMessage("nsh-guest-port", "*", [channel.port2]);
      reportLoad();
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
      windowId = id;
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
    if (windowId === null) return;
    forward(0, windowId, data, "window");
  }
  // The web takes port messages only (see above).
  if (config.hostDocuments) addEventListener("message", onMessage);

  // The web: the first nonce rides first in the fragment (never sent to a
  // server), before the URL's own fragment less any nsh-guest parameter.
  if (issued === null) {
    frame.src = config.url;
  } else {
    const at = config.url.indexOf("#");
    const own = at < 0
      ? ""
      : config.url.slice(at + 1).split("&").filter((part) => part !== "nsh-guest" && !part.startsWith("nsh-guest=")).join("&");
    frame.src = (at < 0 ? config.url : config.url.slice(0, at)) + "#nsh-guest=" + issued + (own ? "&" + own : "");
  }

  return {
    post(g, json) {
      if (stopped || g !== generation) return false;
      const waiting = !port && pending?.g === g ? pending : null;
      if (!port && !waiting) return false;
      if (waiting && waiting.replies.length >= MAX_WAITING_REPLIES) return false;
      let message;
      try {
        message = parse(json);
      } catch {
        return false;
      }
      // Before the document's hello, replies wait for it.
      if (waiting) waiting.replies.push(message);
      else port.postMessage(message);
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
      pending?.own.close();
      pending = null;
      if (loadTimer !== null) clearTimeout(loadTimer);
      for (const stale of offered.values()) stale.close();
      offered.clear();
      if (config.hostDocuments) removeEventListener("message", onMessage);
      frame.removeAttribute("src");
      frame.remove();
    },
  };
}
