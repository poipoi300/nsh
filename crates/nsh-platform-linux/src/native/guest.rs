//! Sandboxed guests (`nsh_core::guest`) on WebKitGTK 6.0.
//!
//! A guest is a `WebKitWebView` of its own, apart from the app's web views:
//!
//! - **Its own ephemeral network session**: no cookies, storage or cache of
//!   the app's (or of any other guest's), gone with the guest.
//! - **A trusted outer document**: NSH loads an empty document of its own
//!   (`about:blank`, a CSP allowing no script of its own and HTTP(S) frames
//!   only) and NSH's relay (`nsh_core::guest::RELAY_SCRIPT`) runs as a user
//!   script of the top frame in an **isolated script world** of this guest's.
//!   The relay makes the guest's opaque sandboxed frame (never
//!   `allow-same-origin`, popups, top navigation, modals or downloads).
//! - **A bridge guests cannot reach**: the script message handler is
//!   registered in that isolated world only, so `window.webkit.messageHandlers`
//!   of the guest's (and every nested frame's) own world has no handler,
//!   and the generic `window.nsh` bridge is never injected. Only the relay
//!   posts to it, and it posts only what came from the guest's window or its
//!   document port.
//! - **Documents and frames**: WebKitGTK names no frame in its policy
//!   decisions or script messages, so frames are told apart by NSH's own
//!   scripts in the isolated world. A second user script of that world runs
//!   at the start of every document of the guest's frame (a direct child of
//!   the outer document; nested frames are left alone), before any script
//!   of the page, and takes the natives it uses then (the DOM it shares
//!   with the page can shadow `document`'s methods by name later). It picks
//!   a random document id, reports the new document to the host (which
//!   makes it the current generation and reports its `Load`), owns the
//!   guest's document port (offered to the page as `"nsh-guest-port"` on
//!   its own window once it loaded) and posts the page's port messages to
//!   the host with that id, with the focus and transient activation of the
//!   guest's own document. It hands the relay a reply port tagged with the
//!   id; the host names the current id to the relay, which binds replies to
//!   that port only. A message or reply of a document that was replaced
//!   carries an id or generation that is no longer current and is dropped;
//!   a reply can never reach the replacing document (its port belongs to
//!   the old one). An `about:` document gets no port, but is a new
//!   document all the same. The generation changes when the new document
//!   starts (WebKitGTK reports no navigation start for frames): until then
//!   the old document is current. This happens whether or not the app
//!   listens, so a guest's ref always knows its document.
//! - **Sender validation at the boundary**: each message is a plain object
//!   one of NSH's scripts built; its fields are read one by one from the
//!   `JSCValue` (never parsed as JSON), the message's length is checked
//!   and the core's ingress gate ([`nsh_core::guest::GuestChannel::admit`])
//!   runs on it before the text is copied or anything is queued for the
//!   engine. `Load`s are paced by the channel's load bucket; one held back
//!   goes out from a timer once the bucket allows.
//! - **Navigation**: subframe and top-level navigation have separate
//!   policies. Frames may load HTTP(S) the app's `webview` capability
//!   allows, `about:`, `data:` and `blob:`; everything else, and every new
//!   window, is refused. The top-level document may load only NSH's own
//!   outer document: any later main-frame load is stopped as it starts and
//!   the guest ends ([`GuestTermination::HostNavigation`]). Main-frame
//!   responses other than NSH's document, and every download, are refused.
//! - **Credentials**: the guest's session accepts no cookies (the
//!   `credentialless` frame attribute WebKitGTK lacks), so a guest keeps no
//!   cookie across requests either.
//! - Permission requests are denied, the context menu is off, and
//!   developer extras and automatic windows are disabled.

use std::{
    cell::Cell,
    rc::{Rc, Weak},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Instant,
};

use gtk4::{gio, glib, prelude::*};
use nsh_core::{
    EventKind,
    guest::{
        GuestChannel, GuestChannelKind, GuestConfig, GuestGeneration, GuestLoad, GuestTermination,
        RELAY_SCRIPT, is_guest_url, wire,
    },
};
use nsh_engine::Access;
use webkit6::{
    NavigationPolicyDecision, NetworkSession, PolicyDecisionType, ResponsePolicyDecision,
    UserContentInjectedFrames, UserContentManager, UserScript, UserScriptInjectionTime, WebView,
    javascriptcore, prelude::*,
};

use super::{Emitter, fill_sized};
use crate::{surface::Surface, view::NshView};

/// The script message handler the relay posts to (in the guest's world).
const HANDLER: &str = "nshGuest";

/// Relay binds asked for, all guests together ([`relay_binds`]).
static RELAY_BINDS: AtomicU64 = AtomicU64::new(0);

/// How many times relays were asked to bind a document's reply port.
pub(crate) fn relay_binds() -> u64 {
    RELAY_BINDS.load(Ordering::Relaxed)
}

/// NSH's outer document: no script of its own, HTTP(S) frames only.
const OUTER: &str = "<!doctype html><html><head><meta charset=\"utf-8\">\
<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; frame-src http: https:; style-src 'unsafe-inline'\">\
<style>html,body{margin:0;width:100%;height:100%;overflow:hidden;background:transparent}\
iframe{display:block;border:0;width:100%;height:100%}</style></head><body></body></html>";

/// How a navigation the policy decides is treated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Navigation {
    /// NSH's own outer document, loading once.
    Outer,
    /// A frame's document (the guest's or a nested one).
    Frame,
    /// Refused.
    Refused,
}

/// Classifies a navigation to `url`. `outer_pending`: NSH asked for its
/// outer document and its navigation has not been decided yet. `allows`:
/// the app's `webview` capability. A main-frame load that is not NSH's
/// gets past this as a frame's (WebKitGTK does not say which frame a
/// navigation is for) and is stopped as it starts.
pub(super) fn classify(
    url: &str,
    outer_pending: bool,
    allows: impl Fn(&str) -> bool,
) -> Navigation {
    let lower = url.to_ascii_lowercase();
    if outer_pending && lower == "about:blank" {
        return Navigation::Outer;
    }
    let local = ["about:", "data:", "blob:"]
        .iter()
        .any(|scheme| lower.starts_with(scheme));
    if local || (is_guest_url(url) && allows(url)) {
        Navigation::Frame
    } else {
        Navigation::Refused
    }
}

/// A message's text, not yet copied: its JavaScript string and its UTF-16
/// length (a lower bound of its UTF-8 bytes, checked by the gate first).
pub(super) struct Text {
    value: javascriptcore::Value,
    pub(super) units: usize,
}

impl Text {
    /// The text, if it survives the copy intact (JavaScriptCore turns a
    /// string with lone surrogates into another one).
    pub(super) fn read(&self) -> Option<String> {
        let text = self.value.to_str().to_string();
        (text.encode_utf16().count() == self.units).then_some(text)
    }
}

impl std::fmt::Debug for Text {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}", self.read())
    }
}

impl PartialEq for Text {
    fn eq(&self, other: &Self) -> bool {
        self.units == other.units && self.read() == other.read()
    }
}

/// A message one of NSH's scripts posted, read field by field.
#[derive(Debug, PartialEq)]
pub(super) enum Envelope {
    /// `{ t: "doc", id }`: a guest document started.
    Document(String),
    /// `{ t: "blank" }`: an `about:` document started (it gets no port).
    Blank,
    /// `{ t: "msg", id, d, f, a, c: "port" }`: from its document port.
    Port {
        id: String,
        text: Text,
        focused: bool,
        activated: bool,
    },
    /// `{ t: "msg", g, d, f, a, c: "window" }`: from the guest's window,
    /// through the relay.
    Window {
        generation: GuestGeneration,
        text: Text,
        focused: bool,
        activated: bool,
    },
}

/// Why a message was dropped before the core's gate.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Malformed {
    /// Not the shape of NSH's scripts.
    Shape,
    /// Its text is over the cap (known from its length, before copying it).
    TooLarge,
}

fn string(value: &javascriptcore::Value, name: &str) -> Option<String> {
    value
        .object_get_property(name)
        .filter(javascriptcore::Value::is_string)
        .map(|v| v.to_str().to_string())
}

/// A document id: 32 lowercase hex digits.
fn document_id(value: &javascriptcore::Value) -> Option<String> {
    string(value, "id").filter(|id| {
        id.len() == 32
            && id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

fn generation(value: &javascriptcore::Value) -> Option<GuestGeneration> {
    let g = value.object_get_property("g")?;
    if !g.is_number() {
        return None;
    }
    let n = g.to_double();
    (n >= 1.0 && n.fract() == 0.0 && n < 9.0e15).then(|| GuestGeneration::from_raw(n as u64))
}

/// Reads `value`. A message's text is not copied: its UTF-16 length is
/// checked against `max_bytes` (a UTF-8 encoding is never shorter than the
/// UTF-16 one), and the copy waits for the core's gate ([`Text::read`]).
pub(super) fn read_envelope(
    value: &javascriptcore::Value,
    max_bytes: usize,
) -> Result<Envelope, Malformed> {
    if !value.is_object() {
        return Err(Malformed::Shape);
    }
    let kind = string(value, "t").ok_or(Malformed::Shape)?;
    match kind.as_str() {
        "doc" => Ok(Envelope::Document(
            document_id(value).ok_or(Malformed::Shape)?,
        )),
        "blank" => Ok(Envelope::Blank),
        "msg" => {
            let channel = string(value, "c")
                .and_then(|c| GuestChannelKind::parse(&c))
                .ok_or(Malformed::Shape)?;
            // Where it came from decides how it names its document.
            let id = document_id(value);
            let g = generation(value);
            match (channel, &id, g) {
                (GuestChannelKind::Port, Some(_), None)
                | (GuestChannelKind::Window, None, Some(_)) => {}
                _ => return Err(Malformed::Shape),
            }
            let data = value
                .object_get_property("d")
                .filter(javascriptcore::Value::is_string)
                .ok_or(Malformed::Shape)?;
            let length = data
                .object_get_property("length")
                .filter(javascriptcore::Value::is_number)
                .map(|l| l.to_double())
                .ok_or(Malformed::Shape)?;
            // NaN (never a string's length) is refused with the rest.
            if !(0.0..=max_bytes as f64).contains(&length) {
                return Err(Malformed::TooLarge);
            }
            let flag = |name| {
                value
                    .object_get_property(name)
                    .is_some_and(|v| v.is_boolean() && v.to_boolean())
            };
            let text = Text {
                value: data,
                units: length as usize,
            };
            let (focused, activated) = (flag("f"), flag("a"));
            Ok(match (id, g) {
                (Some(id), _) => Envelope::Port {
                    id,
                    text,
                    focused,
                    activated,
                },
                (None, Some(generation)) => Envelope::Window {
                    generation,
                    text,
                    focused,
                    activated,
                },
                (None, None) => return Err(Malformed::Shape),
            })
        }
        _ => Err(Malformed::Shape),
    }
}

/// NSH's script at the start of every document of the guest's frame (in the
/// guest's isolated world; see the module doc).
fn document_script(config: &GuestConfig) -> String {
    let ingress = &config.options.ingress;
    format!(
        r#"(() => {{
  "use strict";
  if (window === window.top || window.parent !== window.top) return;
  // The natives used later, taken before any script of the page runs: the
  // DOM this world shares with the page can shadow `document`'s methods by
  // name (`<form name="hasFocus">`), never these.
  const handler = window.webkit.messageHandlers.{HANDLER};
  const post = handler.postMessage.bind(handler);
  const doc = document, win = window, up = parent, nav = navigator;
  const hasFocus = Document.prototype.hasFocus;
  const userActivation = Object.getOwnPropertyDescriptor(Navigator.prototype, "userActivation")?.get;
  const isActive = typeof UserActivation === "function"
    ? Object.getOwnPropertyDescriptor(UserActivation.prototype, "isActive")?.get
    : undefined;
  const stringify = JSON.stringify;
  const encoder = new TextEncoder(), encode = TextEncoder.prototype.encode;
  const now = performance.now.bind(performance);
  const malformed = /\p{{Cs}}/u;
  // A new document all the same, but no port: nothing of NSH's runs in it.
  if (location.protocol === "about:") {{ post({{ t: "blank" }}); return; }}
  const id = Array.from(crypto.getRandomValues(new Uint8Array(16)), (b) => b.toString(16).padStart(2, "0")).join("");
  const max = {max}, burst = {burst}, rate = {rate};
  let credit = burst, last = now();
  const toHost = new MessageChannel();
  const toGuest = new MessageChannel();
  post({{ t: "doc", id }});
  up.postMessage({{ nshGuestDocument: id }}, "*", [toHost.port2]);
  toHost.port1.onmessage = (event) => toGuest.port1.postMessage(event.data);
  let first = true;
  toGuest.port1.onmessage = (event) => {{
    // A hello (the web's handshake, sent by guests written for both) is not
    // the app's: WebKitGTK needs none.
    if (first) {{
      first = false;
      const d = event.data;
      if (d !== null && typeof d === "object" && Object.prototype.hasOwnProperty.call(d, "nshGuestHello")) return;
    }}
    // A token first: nothing else is done with a message past the rate.
    const at = now();
    credit = Math.min(burst, credit + (Math.max(0, at - last) * rate) / 1000);
    last = at;
    if (credit < 1) return;
    credit -= 1;
    let text = event.data;
    if (typeof text === "string") {{
      if (text.length > max) return;
    }} else {{
      try {{ text = stringify(text); }} catch {{ return; }}
    }}
    if (typeof text !== "string" || text.length > max) return;
    if (text.length * 3 > max && encode.call(encoder, text).length > max) return;
    if (malformed.test(text)) return;
    const focused = hasFocus.call(doc);
    const activation = userActivation?.call(nav);
    const activated = focused && activation != null && isActive?.call(activation) === true;
    post({{ t: "msg", id, d: text, f: focused, a: activated, c: "port" }});
  }};
  // The real load only (a page can dispatch its own `load`, or stop it in
  // the bubble phase): captured first, trusted events only.
  const onLoad = (event) => {{
    if (!event.isTrusted) return;
    win.removeEventListener("load", onLoad, true);
    win.postMessage("nsh-guest-port", "*", [toGuest.port2]);
  }};
  win.addEventListener("load", onLoad, true);
}})();"#,
        max = ingress.max_message_bytes,
        burst = ingress.burst,
        rate = ingress.per_second,
    )
}

/// The relay's start in the outer document (the isolated world's top
/// frame): it makes the guest's frame and keeps the relay as `__nshGuest`.
fn bootstrap(config: &GuestConfig) -> String {
    let options = &config.options;
    let relay_config = serde_json::json!({
        "url": &*config.url,
        "title": options.title,
        "sandbox": options.permissions.sandbox(),
        "allow": options.permissions.allow(),
        "maxBytes": options.ingress.max_message_bytes,
        "burst": options.ingress.burst,
        "perSecond": options.ingress.per_second,
        "hostDocuments": true,
        // Each guest has an ephemeral session that keeps no cookies instead.
        "credentialless": false,
    });
    format!(
        "{RELAY_SCRIPT}\n(() => {{\n  const handler = window.webkit.messageHandlers.{HANDLER};\n  const host = {{ send(message) {{ handler.postMessage(message); }} }};\n  const frame = document.createElement(\"iframe\");\n  window.__nshGuest = nshGuestRelay(frame, {relay_config}, host);\n  document.body.append(frame);\n}})();"
    )
}

/// What a guest's signal handlers share.
struct Shared {
    emitter: Emitter,
    channel: Arc<GuestChannel>,
    access: Option<Arc<Access>>,
    /// The relay's script world (its name).
    world: String,
    /// The current guest document's id and generation.
    document: std::cell::RefCell<Option<(String, GuestGeneration)>>,
    /// NSH asked for its outer document; its navigation is not decided yet.
    outer_pending: Cell<bool>,
    /// The outer document committed: main-frame loads now are not NSH's.
    outer_loaded: Cell<bool>,
    /// The guest ended (it reports nothing more).
    ended: Cell<bool>,
    /// A timer will hand on the `Load` the load bucket held back.
    load_timer: Cell<bool>,
    /// The generation whose reply port the relay was last asked to bind.
    bound: Cell<u64>,
    /// The boundary's clock.
    started: Instant,
}

impl Shared {
    fn allows(&self, url: &str) -> bool {
        self.access
            .as_deref()
            .is_none_or(|access| access.allows_webview(url))
    }

    /// Ends the guest with `reason`: closed, reported once.
    fn end(&self, web: &WebView, reason: GuestTermination) {
        if self.ended.replace(true) {
            return;
        }
        let generation = self.channel.current();
        self.channel.close();
        web.evaluate_javascript(
            "window.__nshGuest && window.__nshGuest.stop()",
            Some(&self.world),
            None,
            None::<&gio::Cancellable>,
            |_| {},
        );
        self.emitter
            .emit(EventKind::Message, || wire::terminated(generation, &reason));
    }

    /// The current document's generation, if its id is `id`.
    fn current(&self, id: &str) -> Option<GuestGeneration> {
        self.document
            .borrow()
            .as_ref()
            .filter(|(current, _)| current == id)
            .map(|(_, g)| *g)
    }

    /// One of NSH's scripts posted `value`: the boundary. Documents are
    /// tracked whether or not the app listens; messages are taken only
    /// while it does (nothing would hand them on).
    fn receive(self: &Rc<Self>, web: &WebView, value: &javascriptcore::Value) {
        if self.ended.get() {
            return;
        }
        let listening = self.emitter.listens(EventKind::Message);
        match read_envelope(value, self.channel.policy().max_message_bytes) {
            Ok(Envelope::Document(id)) => {
                if self.current(&id).is_none() {
                    self.start(web, Some(id), listening);
                }
            }
            // The frame's first, empty document is no document of the
            // guest's; a later `about:` one replaces the current document.
            Ok(Envelope::Blank) => {
                if self.channel.current().is_some() {
                    self.start(web, None, listening);
                }
            }
            Ok(Envelope::Port {
                id,
                text,
                focused,
                activated,
            }) if listening => {
                if let Some(generation) = self.current(&id) {
                    self.admit(
                        generation,
                        &text,
                        focused,
                        activated,
                        GuestChannelKind::Port,
                    );
                }
            }
            Ok(Envelope::Window {
                generation,
                text,
                focused,
                activated,
            }) if listening => {
                self.admit(
                    generation,
                    &text,
                    focused,
                    activated,
                    GuestChannelKind::Window,
                );
            }
            _ => {}
        }
    }

    /// A new guest document (`id`, or `None`: an `about:` one with no
    /// port) started: it becomes current here at once, and its `Load` goes
    /// to the app as the load bucket allows. This is all a document's start
    /// costs: the relay is told (it closes the old document's reply port and
    /// binds this one's) only as a `Load` is handed on or a reply goes out,
    /// so a flood of documents asks nothing of the web process.
    fn start(self: &Rc<Self>, web: &WebView, id: Option<String>, listening: bool) {
        let Some(generation) = self.channel.navigate() else {
            return;
        };
        // An `about:` document's empty id never matches a document's.
        *self.document.borrow_mut() = Some((id.unwrap_or_default(), generation));
        if listening {
            let verdict = self.channel.admit_load(self.started.elapsed(), generation);
            self.load(web, verdict);
        }
    }

    /// The script that has the relay bind the current document's reply
    /// port, unless it was asked already (empty: nothing to do).
    fn bind_script(&self) -> String {
        let Some((id, generation)) = self.document.borrow().clone() else {
            return String::new();
        };
        if self.bound.get() >= generation.get() || !self.channel.is_current(generation) {
            return String::new();
        }
        self.bound.set(generation.get());
        RELAY_BINDS.fetch_add(1, Ordering::Relaxed);
        let named = if id.is_empty() {
            "null".to_owned()
        } else {
            format!("\"{id}\"")
        };
        format!(
            "window.__nshGuest && window.__nshGuest.document({}, {named});",
            generation.get()
        )
    }

    /// Has the relay bind the current document's reply port now.
    fn bind(&self, web: &WebView) {
        let script = self.bind_script();
        if !script.is_empty() {
            web.evaluate_javascript(
                &script,
                Some(&self.world),
                None,
                None::<&gio::Cancellable>,
                |_| {},
            );
        }
    }

    /// Acts on the load bucket's verdict: binds the document and emits its
    /// `Load`, or arms a timer for one held back.
    fn load(self: &Rc<Self>, web: &WebView, verdict: GuestLoad) {
        match verdict {
            GuestLoad::Emit(payload) => {
                // Paced with the Loads: the relay binds the document the app
                // hears of.
                self.bind(web);
                self.emitter.emit(EventKind::Message, || payload);
            }
            GuestLoad::Later(wait) if !self.load_timer.replace(true) => {
                let shared: Weak<Self> = Rc::downgrade(self);
                let page = web.downgrade();
                glib::timeout_add_local_once(wait, move || {
                    let (Some(shared), Some(web)) = (shared.upgrade(), page.upgrade()) else {
                        return;
                    };
                    shared.load_timer.set(false);
                    if !shared.ended.get() {
                        let verdict = shared.channel.flush_load(shared.started.elapsed());
                        shared.load(&web, verdict);
                    }
                });
            }
            _ => {}
        }
    }

    /// The gate for a message of document `generation`, before its text is
    /// copied; the copy is checked again (exact UTF-8 size, intact text).
    fn admit(
        &self,
        generation: GuestGeneration,
        text: &Text,
        focused: bool,
        activated: bool,
        channel: GuestChannelKind,
    ) {
        let now = self.started.elapsed();
        if self.channel.admit(now, generation, text.units).is_err() {
            return;
        }
        let max = self.channel.policy().max_message_bytes;
        let Some(data) = text.read().filter(|data| data.len() <= max) else {
            self.channel.cancel();
            return;
        };
        let payload = wire::message(generation, data, focused, Some(activated), channel);
        self.emitter.emit(EventKind::Message, || payload);
    }
}

/// A sandboxed guest: its own web view, network session and relay world.
pub(super) struct GuestHost {
    web: WebView,
    content: UserContentManager,
    /// Its own ephemeral session, and the handler cancelling its downloads.
    session: NetworkSession,
    downloads: Option<glib::SignalHandlerId>,
    shared: Rc<Shared>,
    handlers: Vec<glib::SignalHandlerId>,
    message: Option<glib::SignalHandlerId>,
}

impl GuestHost {
    pub(super) fn new(surface: &Rc<Surface>, view: &NshView, config: &Arc<GuestConfig>) -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let shared = Rc::new(Shared {
            emitter: Emitter {
                surface: Rc::downgrade(surface),
                view: view.downgrade(),
                id: view.id(),
            },
            channel: config.channel.clone(),
            access: surface.native.access.borrow().clone(),
            world: format!("nsh-guest-{}-{n}", std::process::id()),
            document: std::cell::RefCell::new(None),
            outer_pending: Cell::new(false),
            outer_loaded: Cell::new(false),
            ended: Cell::new(false),
            load_timer: Cell::new(false),
            bound: Cell::new(0),
            started: Instant::now(),
        });
        let session = NetworkSession::new_ephemeral();
        let content = UserContentManager::new();
        content.register_script_message_handler(HANDLER, Some(&shared.world));
        content.add_script(&UserScript::for_world(
            &bootstrap(config),
            UserContentInjectedFrames::TopFrame,
            UserScriptInjectionTime::End,
            &shared.world,
            &[],
            &[],
        ));
        content.add_script(&UserScript::for_world(
            &document_script(config),
            UserContentInjectedFrames::AllFrames,
            UserScriptInjectionTime::Start,
            &shared.world,
            &[],
            &[],
        ));
        // No cookies at all: what `credentialless` gives where it exists.
        if let Some(cookies) = session.cookie_manager() {
            cookies.set_accept_policy(webkit6::CookieAcceptPolicy::Never);
        }
        let web = WebView::builder()
            .network_session(&session)
            .user_content_manager(&content)
            .build();
        if let Some(settings) = WebViewExt::settings(&web) {
            settings.set_javascript_can_open_windows_automatically(false);
            settings.set_enable_developer_extras(false);
            settings.set_enable_back_forward_navigation_gestures(false);
            settings.set_enable_media_stream(false);
        }
        let message = {
            let shared = shared.clone();
            let page = web.downgrade();
            content.connect_script_message_received(Some(HANDLER), move |_, value| {
                if let Some(web) = page.upgrade() {
                    shared.receive(&web, value);
                }
            })
        };
        let mut handlers = vec![
            policy(&web, &shared),
            web.connect_permission_request(|_, request| {
                request.deny();
                true
            }),
            web.connect_context_menu(|_, _, _| true),
            web.connect_load_changed({
                let shared = shared.clone();
                move |web, event| match event {
                    webkit6::LoadEvent::Started if shared.outer_loaded.get() => {
                        // Not NSH's document: stop it before it commits.
                        web.stop_loading();
                        shared.end(web, GuestTermination::HostNavigation);
                    }
                    // Committed, not finished: the outer document finishes
                    // only once the guest's frame does, which a guest can
                    // put off for ever.
                    webkit6::LoadEvent::Committed if !shared.ended.get() => {
                        shared.outer_loaded.set(true);
                    }
                    _ => {}
                }
            }),
            // No error pages; the guest's failures are its own.
            web.connect_load_failed(|_, _, _, _| true),
            web.connect_web_process_terminated({
                let shared = shared.clone();
                move |web, reason| {
                    log::warn!(target: "js", "sandboxed guest: its process ended ({reason:?})");
                    shared.end(web, GuestTermination::Crashed);
                }
            }),
        ];
        let downloads = session.connect_download_started(|_, download| download.cancel());
        handlers.push(web.connect_map({
            let shared = shared.clone();
            // Loaded once mapped, as `super::web` does (DMA-BUF renderer).
            move |web| {
                if !shared.outer_pending.get() && !shared.outer_loaded.get() && !shared.ended.get()
                {
                    shared.outer_pending.set(true);
                    web.load_html(OUTER, None);
                }
            }
        }));
        fill_sized(view, web.upcast_ref());
        GuestHost {
            web,
            content,
            session,
            downloads: Some(downloads),
            shared,
            handlers,
            message: Some(message),
        }
    }

    /// The guest, for a reply outside the hosts' borrow.
    pub(super) fn reply_target(&self) -> Reply {
        Reply {
            web: self.web.clone(),
            shared: self.shared.clone(),
        }
    }
}

/// A guest a reply goes to ([`GuestHost::reply_target`]).
pub(super) struct Reply {
    web: WebView,
    shared: Rc<Shared>,
}

impl Reply {
    /// Sends `data` to the guest document `generation`, if it is still
    /// current here and in the relay ([`nsh_core::Command::GuestPost`]),
    /// binding its reply port first if the relay was not asked to yet.
    pub(super) fn send(&self, generation: u64, data: &str) {
        let channel = &self.shared.channel;
        let generation = GuestGeneration::from_raw(generation);
        if !channel.is_current(generation) || data.len() > channel.policy().max_message_bytes {
            return;
        }
        let Ok(literal) = serde_json::to_string(data) else {
            return;
        };
        let script = format!(
            "{}window.__nshGuest && window.__nshGuest.post({}, {literal})",
            self.shared.bind_script(),
            generation.get()
        );
        self.web.evaluate_javascript(
            &script,
            Some(&self.shared.world),
            None,
            None::<&gio::Cancellable>,
            |_| {},
        );
    }
}

impl Drop for GuestHost {
    fn drop(&mut self) {
        self.shared.ended.set(true);
        self.shared.channel.close();
        self.web.stop_loading();
        for id in self.handlers.drain(..) {
            self.web.disconnect(id);
        }
        if let Some(id) = self.message.take() {
            self.content.disconnect(id);
        }
        if let Some(id) = self.downloads.take() {
            self.session.disconnect(id);
        }
        self.content
            .unregister_script_message_handler(HANDLER, Some(&self.shared.world));
    }
}

/// The guest's navigation and response policy (see the module doc).
fn policy(web: &WebView, shared: &Rc<Shared>) -> glib::SignalHandlerId {
    let shared = shared.clone();
    web.connect_decide_policy(move |_, decision, kind| match kind {
        PolicyDecisionType::NewWindowAction => {
            decision.ignore();
            true
        }
        PolicyDecisionType::NavigationAction => {
            let action = decision
                .downcast_ref::<NavigationPolicyDecision>()
                .and_then(|d| d.navigation_action());
            let url = action
                .as_ref()
                .and_then(|a| a.request())
                .and_then(|r| r.uri())
                .map(|u| u.to_string())
                .unwrap_or_default();
            let navigation = if shared.ended.get() {
                Navigation::Refused
            } else {
                classify(&url, shared.outer_pending.get(), |url| shared.allows(url))
            };
            match navigation {
                Navigation::Outer => {
                    shared.outer_pending.set(false);
                    false
                }
                Navigation::Frame => false,
                Navigation::Refused => {
                    log::warn!(target: "js", "sandboxed guest: navigation to {url} refused");
                    decision.ignore();
                    true
                }
            }
        }
        PolicyDecisionType::Response => {
            let Some(response) = decision.downcast_ref::<ResponsePolicyDecision>() else {
                return false;
            };
            // The main frame shows only NSH's document; nothing downloads.
            let main = response.is_main_frame_main_resource() && shared.outer_loaded.get();
            if main || !response.is_mime_type_supported() || is_attachment(response) {
                response.ignore();
                return true;
            }
            false
        }
        _ => false,
    })
}

fn is_attachment(decision: &ResponsePolicyDecision) -> bool {
    decision
        .response()
        .and_then(|response| response.http_headers())
        .and_then(|headers| headers.content_disposition())
        .is_some_and(|(kind, _)| kind.eq_ignore_ascii_case("attachment"))
}

#[cfg(test)]
mod tests;
