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
 *           hostDocuments }
 * host.send(message) gets plain objects:
 *   { t: "load", g }                          a guest document loaded
 *   { t: "msg", g, d, f, a, c }               a message: generation, JSON
 *                                             text, focused, activated,
 *                                             "port" | "window"
 *
 * Documents and their ports:
 * - Without hostDocuments (the web) the relay numbers guest documents as
 *   they load and gives each one a MessagePort of its own: it posts
 *   "nsh-guest-port" with the port to the guest's window.
 * - With hostDocuments (WebKitGTK) a script of NSH's in the guest
 *   document's own isolated world owns the guest's port and talks to the
 *   host directly; it hands the relay a reply port tagged with a random
 *   document id, and the host binds that id to a generation
 *   (document(generation, id)). Replies go only to the bound port.
 * Either way a port belongs to one document: a reply never reaches the
 * document that replaced it.
 */
function nshGuestRelay(frame, config, host) {
  "use strict";
  const encoder = new TextEncoder();
  let generation = 0;
  let port = null;
  let stopped = false;
  let credit = config.burst;
  let last = performance.now();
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
  // Credentialless where the engine has it (no cookies of the guest's site).
  try { frame.credentialless = true; } catch { /* not supported */ }

  // The guest's frame has the focus, and the engine's transient activation
  // is set: what a real click or key in it gives (it propagates to this
  // document). Clicks elsewhere move the focus away; synthetic events never
  // activate.
  function measure() {
    const focused = document.hasFocus() && document.activeElement === frame;
    const activated = focused && navigator.userActivation?.isActive === true;
    return [focused, activated];
  }

  // Caps checked before anything crosses to the host (which checks them
  // again before queueing or parsing).
  function admit(text) {
    if (typeof text !== "string" || text.length > config.maxBytes) return false;
    if (encoder.encode(text).length > config.maxBytes) return false;
    const now = performance.now();
    credit = Math.min(config.burst, credit + (Math.max(0, now - last) * config.perSecond) / 1000);
    last = now;
    if (credit < 1) return false;
    credit -= 1;
    return true;
  }

  function forward(g, data, channel) {
    if (stopped || !g) return;
    let text;
    try {
      text = typeof data === "string" ? data : JSON.stringify(data);
    } catch {
      return;
    }
    if (!admit(text)) return;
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
  addEventListener("message", onMessage);

  frame.src = config.url;

  return {
    post(g, json) {
      if (stopped || !port || g !== generation) return false;
      let message;
      try {
        message = JSON.parse(json);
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
      removeEventListener("message", onMessage);
      frame.removeAttribute("src");
      frame.remove();
    },
  };
}
