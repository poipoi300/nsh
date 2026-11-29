//! Sandboxed guest documents: an HTTP(S) page the app shows without trusting
//! it ([`sandboxed_guest`](crate::element::sandboxed_guest)).
//!
//! A guest is not a [`WebView`](crate::element::WebView): the page never
//! sees the generic `window.nsh` bridge, the app's cookies or storage, or
//! the document around it. The platform loads a trusted outer document of
//! NSH's own and the guest in an opaque sandboxed frame inside it
//! (`allow-scripts` and `allow-forms` by default, never
//! `allow-same-origin`, popups, top navigation, modals or downloads). NSH's
//! relay in the outer document (`guest_relay.js`) is the only code that
//! talks to the app. The page talks to the app in one of two ways:
//!
//! - **Document port** (recommended, the only way on the web): once each
//!   guest document has loaded, NSH posts the string `"nsh-guest-port"`
//!   with a transferred `MessagePort` to it: from its parent on the web,
//!   from the document's own window on WebKitGTK (NSH's script in the
//!   guest's isolated world). A page takes the first such message whose
//!   `source` is `parent` or `window`, and posts `{ nshGuestHello: nonce }`
//!   on it first. On WebKitGTK no nonce is given and none is needed (NSH's
//!   script in each document tells documents apart); a hello sent anyway
//!   is dropped. On the web the web cannot tell which document of a frame
//!   a post reaches (one that replaced the loaded document in between gets
//!   it), so a port opens only once the document holding it said hello
//!   with the nonce that port was issued for:
//!   - Each nonce opens one port, the next loaded document's. The first is
//!     in the fragment of the URL NSH loads: `#nsh-guest=<nonce>`, then `&`
//!     and the URL's own fragment without any `nsh-guest` parameter. Each
//!     later one is the first message on a port that opened,
//!     `{ nshGuestNonce: next }` (NSH's, not the app's), known only to the
//!     document holding that port: it hands `next` on (`#nsh-guest=<next>`) to a document it
//!     navigates to. A nonce is spent once a later document loaded, used
//!     or not: one left in a URL (reloaded, gone back to, or carried on by
//!     a navigation that keeps the fragment) opens nothing.
//!   - A guest reads and **scrubs** the nonce at once, at the top of its
//!     first script, so that no navigation before its hello carries it on
//!     (`location.pathname = …` and `location.search = …` keep the
//!     fragment, and the document they load could get the port meant for
//!     this one):
//!     ```js
//!     const [first, ...own] = location.hash.slice(1).split("&");
//!     const nonce = first.startsWith("nsh-guest=") ? first.slice(10) : null;
//!     if (nonce !== null) history.replaceState(history.state, "",
//!       location.href.split("#")[0] + (own.length ? "#" + own.join("&") : ""));
//!     ```
//!     The absolute URL, not `location.pathname`: a relative one resolves
//!     against a `<base href>` before the script, and a path that starts
//!     with `//` reads as another host (either throws `SecurityError` and
//!     leaves the nonce in place).
//!   - The guest's URL answers the document itself (200): an HTTP redirect
//!     keeps the fragment, so its target would hold the nonce. Within its
//!     own origin, the document's navigation timing entry keeps the URL as
//!     loaded.
//!
//!   Until its hello nothing a document sends is taken and the app's
//!   replies wait (a few); any other first message closes the port.
//!   Messages a page posts on its open port reach the app with that
//!   document's generation, and the app's replies ([`GuestRef::post`]) go
//!   only to that port. A port belongs to one document: a reply can never
//!   reach the document that replaced it.
//! - **Window** (WebKitGTK only): `parent.postMessage(json, "*")`. Accepted
//!   from the guest's window only ([`GuestChannelKind::Window`]), with the
//!   generation of the document that sent it: NSH's script in each document
//!   announces it to the relay before any script of the page runs, and a
//!   message is taken only while its document is current. The web takes no
//!   window messages: there every document of the frame shares one window
//!   and nothing of NSH's runs in the guest's documents, so one that never
//!   finishes loading could speak for its predecessor. Replies go to the
//!   document port only.
//!
//! Every message carries a [`GuestGeneration`] NSH issues per guest
//! document and the focus NSH measured when it received it; WebKitGTK also
//! reports the guest's own transient user activation, which the web cannot
//! attest ([`GuestMessage::activated`], [`GuestCapabilities`]). Nothing the
//! page sends sets them. A new document (a navigation of the guest's frame,
//! a reload, `document.open`, `about:blank`), a crash, an unmount or a
//! replacement invalidates the generation; from then on messages of the
//! old one are dropped in both directions. The web numbers a document when
//! it loads, WebKitGTK when it starts (neither engine reports when a
//! frame's navigation starts); until then the old document is current, and
//! its replies still reach only it. On the web a document that never
//! finishes loading is never numbered: it shows, but gets no port and can
//! send nothing, and no [`GuestEvent::Load`] reports it.
//!
//! Ingress limits ([`GuestIngressPolicy`]) apply at the platform's first
//! host-side boundary, before any message is queued for the engine or its
//! JSON parsed ([`GuestChannel::admit`]): a size cap on the message's UTF-8
//! bytes, a token bucket (burst and sustained rate, on the clock the
//! platform passes) and a bound on the messages delivered but not yet
//! handled. A rejected message is dropped without an event of its own.
//! NSH's scripts take a token before they serialize or measure a message.
//! `Load` events have a bucket of their own and at most one waits for the
//! app ([`GuestChannel::admit_load`]): a flood of documents is paced, and
//! the latest document is always reported, perhaps later. A held-back
//! `Load` can follow messages of its document.
//!
//! Credentials: a guest never sees the app's cookies or storage. On
//! WebKitGTK each guest has an ephemeral session that keeps none; on the
//! web guests are `credentialless` frames, which share the one store
//! Chromium keeps per page ([`GuestOptions::shared_credentials`]).
//!
//! Only platforms that meet the whole contract show guests
//! ([`sandboxed_guest_available`](crate::element::sandboxed_guest_available),
//! [`sandboxed_guest_capabilities`](crate::element::sandboxed_guest_capabilities),
//! [`crate::platform::Environment::sandboxed_guests`]): the web in browsers
//! with `credentialless` frames, and Linux with WebKitGTK. Elsewhere the
//! core never hands the guest's URL to the platform and the element reports
//! [`GuestTermination::Unsupported`].

use std::{
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

/// The default cap on one message's UTF-8 bytes (256 KiB).
pub const DEFAULT_MAX_MESSAGE_BYTES: usize = 256 * 1024;

/// What the guest's frame may do. Popups, top-level navigation, modal
/// dialogs, downloads and the guest's own origin are always denied.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuestPermissions {
    /// The page runs scripts (`allow-scripts`; default yes).
    pub scripts: bool,
    /// The page submits forms (`allow-forms`; default yes).
    pub forms: bool,
    /// The page may ask to show an element full screen (the frame's
    /// `allow="fullscreen"`; default no).
    pub fullscreen: bool,
    /// The page may write the clipboard after a user gesture (the frame's
    /// `allow="clipboard-write"`; default no).
    pub clipboard_write: bool,
}

impl Default for GuestPermissions {
    fn default() -> Self {
        Self {
            scripts: true,
            forms: true,
            fullscreen: false,
            clipboard_write: false,
        }
    }
}

impl GuestPermissions {
    /// The frame's `sandbox` attribute.
    pub fn sandbox(&self) -> String {
        let mut tokens = Vec::new();
        if self.scripts {
            tokens.push("allow-scripts");
        }
        if self.forms {
            tokens.push("allow-forms");
        }
        tokens.join(" ")
    }

    /// The frame's `allow` attribute (permissions policy).
    pub fn allow(&self) -> String {
        let mut features = Vec::new();
        if self.fullscreen {
            features.push("fullscreen");
        }
        if self.clipboard_write {
            features.push("clipboard-write");
        }
        features.join("; ")
    }
}

/// How much a guest may send the app ([`GuestChannel::admit`]).
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuestIngressPolicy {
    /// The most UTF-8 bytes one message may have (256 KiB by default).
    pub max_message_bytes: usize,
    /// Messages accepted in a burst: the token bucket's size (32). 0: no
    /// message is ever accepted.
    pub burst: u32,
    /// Messages accepted per second once the burst is spent: the bucket's
    /// refill rate (60). 0: the burst only, ever. `Load` events use the
    /// same burst and rate, but at least 1 each, so the latest document is
    /// always reported.
    pub per_second: u32,
    /// Messages accepted but not yet handled by the app (16): past it, new
    /// ones are dropped until the app catches up.
    pub max_pending: usize,
}

impl Default for GuestIngressPolicy {
    fn default() -> Self {
        Self {
            max_message_bytes: DEFAULT_MAX_MESSAGE_BYTES,
            burst: 32,
            per_second: 60,
            max_pending: 16,
        }
    }
}

/// How a guest is shown ([`sandboxed_guest`](crate::element::sandboxed_guest)).
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GuestOptions {
    /// The frame's accessible title.
    pub title: String,
    /// What the guest's frame may do.
    pub permissions: GuestPermissions,
    /// How much it may send the app.
    pub ingress: GuestIngressPolicy,
    /// The guest may share its credentials (cookies and the like) with the
    /// page's other guests that allow it too (default no). Where every
    /// guest has credentials of its own
    /// ([`GuestCapabilities::separate_credentials`]) this changes nothing;
    /// on the web, whose guests in one page share one store, a guest that
    /// does not allow it is shown only while no other guest has used the
    /// page's store, and no other guest is shown after it.
    pub shared_credentials: bool,
}

/// What a platform's guests can promise
/// ([`sandboxed_guest_capabilities`](crate::element::sandboxed_guest_capabilities),
/// [`crate::platform::Environment::sandboxed_guests`]).
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GuestCapabilities {
    /// Guests show here (see the module doc for what that takes).
    pub available: bool,
    /// The engine attests that the user activated the guest itself
    /// ([`GuestMessage::activated`] is `Some`). The web cannot: the relay
    /// runs in the app's page, whose activation the app's own clicks set
    /// too.
    pub activation: bool,
    /// Each guest has a credential store of its own (WebKitGTK: an
    /// ephemeral network session per guest that keeps no cookies). On the
    /// web every guest of a page shares the one `credentialless` store
    /// Chromium keeps per page ([`GuestOptions::shared_credentials`]).
    pub separate_credentials: bool,
    /// A generation names exactly one document (WebKitGTK: NSH's script in
    /// each document numbers it, for port and window messages). On the web
    /// a port's generation names the document that proved it knows that
    /// port's nonce: the first loaded document, from the fragment of the
    /// URL NSH loaded, or one a document with an open port handed the next
    /// nonce to. The web cannot tell which document of a frame received a
    /// port, so it relies on the guest: it must scrub the nonce from its
    /// URL before it navigates, and its URL must answer without a redirect
    /// (see the module doc). A document without a live nonce never gets a
    /// working port there.
    pub exact_documents: bool,
}

impl GuestCapabilities {
    /// Guests that show, with neither attested activation nor credentials
    /// of their own (add them with the `with_` methods).
    pub fn isolated() -> Self {
        Self {
            available: true,
            ..Self::default()
        }
    }

    /// With [`activation`](Self::activation) set to `yes`.
    pub fn with_activation(mut self, yes: bool) -> Self {
        self.activation = yes;
        self
    }

    /// With [`separate_credentials`](Self::separate_credentials) set to
    /// `yes`.
    pub fn with_separate_credentials(mut self, yes: bool) -> Self {
        self.separate_credentials = yes;
        self
    }

    /// With [`exact_documents`](Self::exact_documents) set to `yes`.
    pub fn with_exact_documents(mut self, yes: bool) -> Self {
        self.exact_documents = yes;
        self
    }
}

/// One guest document, as NSH numbers them: a new document (a navigation
/// of the guest's frame, a reload) has a new generation. Guest input never
/// sets it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct GuestGeneration(u64);

impl GuestGeneration {
    /// The generation numbered `raw` (platforms carry generations as
    /// numbers to their relay and back).
    #[doc(hidden)]
    pub fn from_raw(raw: u64) -> Self {
        Self(raw)
    }

    /// Its number.
    pub fn get(self) -> u64 {
        self.0
    }

    /// Whether it is the guest's first document (generation 1): NSH numbers
    /// a guest's documents from 1, in order. A coalesced
    /// [`GuestEvent::Load`] can report a later document first, so "a Load
    /// that is not the first document's" is `!generation.is_first()`, not
    /// "the second Load".
    pub fn is_first(self) -> bool {
        self.0 == 1
    }
}

/// Which way a guest message came ([`GuestMessage::channel`]).
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuestChannelKind {
    /// The document's own port: its generation is exact.
    Port,
    /// `parent.postMessage` from the guest's window (WebKitGTK only): its
    /// generation is its document's (NSH's script announces each document
    /// to the relay before any script of the page runs). The web takes no
    /// window messages: there the relay cannot tell which document of the
    /// frame sent one.
    Window,
}

impl GuestChannelKind {
    /// Its name on the wire (`"port"`, `"window"`).
    #[doc(hidden)]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Port => "port",
            Self::Window => "window",
        }
    }

    /// The kind named `name` on the wire.
    #[doc(hidden)]
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "port" => Some(Self::Port),
            "window" => Some(Self::Window),
            _ => None,
        }
    }
}

/// A message from the guest ([`GuestEvent::Message`]).
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuestMessage {
    /// The document that sent it.
    pub generation: GuestGeneration,
    /// The message as JSON text (at most
    /// [`GuestIngressPolicy::max_message_bytes`] bytes, not yet parsed).
    pub data: String,
    /// The guest's frame had the focus when NSH received it. On the web
    /// this is the app page's focus: the frame is its focused element,
    /// which the app's own code or a Tab from the app can make it.
    pub focused: bool,
    /// Whether the user had just activated the guest itself (a real click
    /// or key in it, the engine's transient activation) while it had the
    /// focus: `Some` where the engine attests it (WebKitGTK; see
    /// [`GuestCapabilities::activation`]), `None` where it cannot (the
    /// web, where the app page's activation is all the relay sees and the
    /// app's own clicks set it too). Synthetic events, other frames and
    /// the app's own clicks never make it `Some(true)`.
    pub activated: Option<bool>,
    /// Which way it came.
    pub channel: GuestChannelKind,
}

/// Why a guest stopped ([`GuestEvent::Terminated`]).
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuestTermination {
    /// This platform cannot isolate guests, or not this one (the web: the
    /// browser has no `credentialless` frames, or the guest's credentials
    /// would be shared, see [`GuestOptions::shared_credentials`]): the URL
    /// was never loaded.
    Unsupported,
    /// The URL is not HTTP(S), or the app's `webview` capability does not
    /// allow it: it was never loaded.
    Denied,
    /// The engine's web content process ended.
    Crashed,
    /// Something tried to navigate the outer document; the guest was
    /// stopped.
    HostNavigation,
}

/// What a guest reports
/// ([`SandboxedGuest::on_event`](crate::element::SandboxedGuest::on_event)).
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuestEvent {
    /// A new guest document: WebKitGTK reports it as it starts, the web
    /// once it loaded (the web reports nothing earlier). Its port is
    /// offered to it once it loaded. Loads are paced like messages, with a
    /// bucket of their own (a message flood never holds one back), and at
    /// most one waits for the app: documents that start meanwhile fold into
    /// it, and `generation` is the document current when the app handles
    /// it. The latest document is always reported, only perhaps later, so
    /// the first `Load` an app hears of can be a later document's: a
    /// navigation away from the first document is a `Load` whose
    /// generation is not [first](GuestGeneration::is_first), not "the
    /// second Load". On the web its port opens at the document's hello.
    Load {
        /// The current document.
        generation: GuestGeneration,
    },
    /// The guest sent a message.
    Message(GuestMessage),
    /// The guest stopped: nothing more comes from it.
    Terminated {
        /// The document that was current, if one had loaded.
        generation: Option<GuestGeneration>,
        /// Why.
        reason: GuestTermination,
    },
}

/// Why a message was not admitted ([`GuestChannel::admit`]).
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuestRejection {
    /// The guest is closed (unmounted, crashed, replaced).
    Closed,
    /// It came from a document that is no longer current.
    Stale,
    /// It is larger than the policy's cap.
    TooLarge,
    /// The token bucket is empty.
    RateLimited,
    /// Too many messages wait for the app.
    QueueFull,
}

/// Why [`GuestRef::post`] sent nothing.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuestPostError {
    /// The ref is not on a mounted guest, or the guest is closed.
    Closed,
    /// The generation is no longer current.
    Stale,
    /// The message is larger than the policy's cap.
    TooLarge,
}

/// How many messages a guest's boundary saw ([`GuestChannel::counts`]).
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GuestCounts {
    /// Admitted: handed on to the engine.
    pub admitted: u64,
    /// Rejected at the boundary (never queued).
    pub rejected: u64,
    /// Delivered to the app's listener.
    pub delivered: u64,
    /// Admitted but dropped at delivery (stale or closed by then).
    pub dropped: u64,
    /// Replies the app posted that the platform was asked to send.
    pub posted: u64,
    /// `Load` events handed on to the engine.
    pub loads: u64,
}

/// What to do about a guest document's `Load`
/// ([`GuestChannel::admit_load`], [`GuestChannel::flush_load`]).
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq)]
pub enum GuestLoad {
    /// Hand this payload to the engine now.
    Emit(crate::EventPayload),
    /// The load bucket is empty: call [`GuestChannel::flush_load`] after
    /// this long.
    Later(Duration),
    /// Nothing to hand on (a `Load` already waits for the app and will
    /// report the current document, nothing is owed, or the guest closed).
    Nothing,
}

/// The URL and options of a guest, as the platform reads them when it makes
/// the guest, with the channel it reports through.
#[derive(Debug)]
pub struct GuestConfig {
    /// The guest document's HTTP(S) URL.
    pub url: Arc<str>,
    /// How it is shown.
    pub options: GuestOptions,
    /// What the platform and the core share.
    pub channel: Arc<GuestChannel>,
}

impl PartialEq for GuestConfig {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.channel, &other.channel)
            && self.url == other.url
            && self.options == other.options
    }
}

/// The token bucket. Its tokens are fixed point (thousandths of a message)
/// so refills are exact for any rate.
#[derive(Debug)]
struct Bucket {
    tokens: u64,
    last: Option<Duration>,
}

const TOKEN: u64 = 1000;

#[derive(Debug)]
struct State {
    /// The current document's generation (0: none loaded yet).
    generation: u64,
    /// Mounted and neither crashed nor replaced.
    open: bool,
    bucket: Bucket,
    /// Admitted, not yet delivered or dropped.
    pending: usize,
    /// The `Load` events' own bucket (the policy's burst and rate).
    loads: Bucket,
    /// A `Load` was handed on and the app has not handled it yet.
    load_waiting: bool,
    /// A document started whose `Load` was not handed on yet.
    load_owed: bool,
    counts: GuestCounts,
}

impl Bucket {
    /// Refills for the time since the last refill, at `per_second` up to
    /// `burst` messages. A clock that goes backwards does not refill (and
    /// does not move the reference back). A full bucket keeps nothing more:
    /// this is the usual token bucket, which on whole-millisecond arrivals
    /// admits exactly what the generic cell rate algorithm does (between
    /// them it credits only whole milliseconds, so it is at most a
    /// millisecond late, never early, and never admits more than the burst
    /// and the rate allow). A sender that checks less often than the rate
    /// loses what overflows a small burst: at a burst of 1 and 999 a
    /// second, one message a millisecond gets 500 a second through.
    fn refill(&mut self, now: Duration, burst: u32, per_second: u32) {
        let capacity = u64::from(burst) * TOKEN;
        let Some(last) = self.last else {
            self.last = Some(now);
            return;
        };
        if now <= last {
            return;
        }
        // Whole milliseconds only: tokens per millisecond = per_second *
        // TOKEN / 1000 = per_second.
        let elapsed = (now - last).as_millis();
        let refill = elapsed.saturating_mul(u128::from(per_second));
        let refill = u64::try_from(refill).unwrap_or(u64::MAX);
        self.tokens = self.tokens.saturating_add(refill).min(capacity);
        // The reference moves by the time credited only, so the part of a
        // millisecond not credited yet carries over (calls less than a
        // millisecond apart still refill). A full bucket, or one with no
        // rate, banks nothing: there it moves to now.
        self.last = Some(if self.tokens >= capacity || per_second == 0 {
            now
        } else {
            last + Duration::from_millis(u64::try_from(elapsed).unwrap_or(u64::MAX))
        });
    }

    /// Takes a token, if one is there.
    fn take(&mut self) -> bool {
        let ok = self.tokens >= TOKEN;
        if ok {
            self.tokens -= TOKEN;
        }
        ok
    }

    /// How long until a token is there at `per_second` (none: never),
    /// counted from the reference. The reference is less than a
    /// millisecond behind the clock, so a wait counted from the clock is
    /// never early, and at most a millisecond late.
    fn wait(&self, per_second: u32) -> Option<Duration> {
        let missing = TOKEN.saturating_sub(self.tokens);
        (per_second > 0)
            .then(|| Duration::from_millis(missing.div_ceil(u64::from(per_second)).max(1)))
    }
}

/// What a guest's platform side and the core share: the current generation,
/// the ingress gate and the dispatch counts. Platforms call
/// [`admit`](Self::admit) at their first host-side boundary and
/// [`navigate`](Self::navigate) / [`close`](Self::close) as documents come
/// and go; the core calls [`deliver`](Self::deliver) as the app handles
/// messages.
#[derive(Debug)]
pub struct GuestChannel {
    policy: GuestIngressPolicy,
    state: Mutex<State>,
}

impl GuestChannel {
    /// A channel enforcing `policy`, with no document yet.
    pub fn new(policy: GuestIngressPolicy) -> Self {
        let tokens = u64::from(policy.burst) * TOKEN;
        let load_tokens = u64::from(policy.burst.max(1)) * TOKEN;
        Self {
            policy,
            state: Mutex::new(State {
                generation: 0,
                open: true,
                bucket: Bucket { tokens, last: None },
                pending: 0,
                loads: Bucket {
                    tokens: load_tokens,
                    last: None,
                },
                load_waiting: false,
                load_owed: false,
                counts: GuestCounts::default(),
            }),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        // A panic while the lock was held leaves plain numbers behind.
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The policy it enforces.
    pub fn policy(&self) -> &GuestIngressPolicy {
        &self.policy
    }

    /// The current document's generation, once one has started.
    pub fn current(&self) -> Option<GuestGeneration> {
        let state = self.state();
        (state.open && state.generation != 0).then_some(GuestGeneration(state.generation))
    }

    /// Whether the guest is open (mounted, neither crashed nor replaced).
    pub fn is_open(&self) -> bool {
        self.state().open
    }

    /// A new guest document starts (the platform saw its frame navigate):
    /// its generation, which replaces the current one. Messages of earlier
    /// documents are dropped from now on.
    pub fn navigate(&self) -> Option<GuestGeneration> {
        let mut state = self.state();
        if !state.open {
            return None;
        }
        state.generation += 1;
        Some(GuestGeneration(state.generation))
    }

    /// The relay numbered a new document `generation` (the web, where the
    /// relay sees documents start): it becomes current when it is newer.
    pub fn begin(&self, generation: GuestGeneration) -> bool {
        let mut state = self.state();
        if !state.open || generation.0 <= state.generation {
            return false;
        }
        state.generation = generation.0;
        true
    }

    /// The guest ends (unmount, crash, replacement): nothing more is
    /// admitted, delivered or posted.
    pub fn close(&self) {
        self.state().open = false;
    }

    /// Whether `generation` is the current document's.
    pub fn is_current(&self, generation: GuestGeneration) -> bool {
        let state = self.state();
        state.open && generation.0 != 0 && generation.0 == state.generation
    }

    /// The boundary check for a message of `bytes` UTF-8 bytes from
    /// `generation`, at `now` on the platform's monotonic clock: admits it
    /// (counted as pending until [`deliver`](Self::deliver)) or rejects it.
    /// Nothing else may queue or parse a guest message before this.
    pub fn admit(
        &self,
        now: Duration,
        generation: GuestGeneration,
        bytes: usize,
    ) -> Result<(), GuestRejection> {
        let mut state = self.state();
        let verdict = self.check(&mut state, now, generation, bytes);
        match verdict {
            Ok(()) => {
                state.pending += 1;
                state.counts.admitted += 1;
            }
            Err(_) => state.counts.rejected += 1,
        }
        verdict
    }

    fn check(
        &self,
        state: &mut State,
        now: Duration,
        generation: GuestGeneration,
        bytes: usize,
    ) -> Result<(), GuestRejection> {
        if !state.open {
            return Err(GuestRejection::Closed);
        }
        if generation.0 == 0 || generation.0 != state.generation {
            return Err(GuestRejection::Stale);
        }
        if bytes > self.policy.max_message_bytes {
            return Err(GuestRejection::TooLarge);
        }
        // Refill before the queue check, so time spent waiting counts.
        state
            .bucket
            .refill(now, self.policy.burst, self.policy.per_second);
        if state.pending >= self.policy.max_pending {
            return Err(GuestRejection::QueueFull);
        }
        if !state.bucket.take() {
            return Err(GuestRejection::RateLimited);
        }
        Ok(())
    }

    /// An admitted message the platform could not hand on after all (its
    /// text turned out over the cap or malformed once read): releases its
    /// place in the pending queue, counted as dropped.
    pub fn cancel(&self) {
        let mut state = self.state();
        state.pending = state.pending.saturating_sub(1);
        state.counts.dropped += 1;
    }

    /// The current document `generation` started (or loaded, where the
    /// platform sees no start), at `now`: whether to hand its `Load` on now,
    /// later ([`flush_load`](Self::flush_load) after the delay) or not at
    /// all (a `Load` already waits and will report it). Call it after
    /// [`navigate`](Self::navigate) or [`begin`](Self::begin).
    pub fn admit_load(&self, now: Duration, generation: GuestGeneration) -> GuestLoad {
        let mut state = self.state();
        if !state.open || generation.0 == 0 || generation.0 != state.generation {
            return GuestLoad::Nothing;
        }
        state.load_owed = true;
        self.owed_load(&mut state, now)
    }

    /// Hands on an owed `Load` once the load bucket allows it (the platform
    /// calls it when [`GuestLoad::Later`] said to).
    pub fn flush_load(&self, now: Duration) -> GuestLoad {
        let mut state = self.state();
        self.owed_load(&mut state, now)
    }

    fn owed_load(&self, state: &mut State, now: Duration) -> GuestLoad {
        if !state.open || !state.load_owed {
            return GuestLoad::Nothing;
        }
        if state.load_waiting {
            // The waiting one reports the document current when handled.
            state.load_owed = false;
            return GuestLoad::Nothing;
        }
        let (burst, per_second) = self.load_pace();
        state.loads.refill(now, burst, per_second);
        if !state.loads.take() {
            return state
                .loads
                .wait(per_second)
                .map_or(GuestLoad::Nothing, GuestLoad::Later);
        }
        state.load_owed = false;
        state.load_waiting = true;
        state.counts.loads += 1;
        GuestLoad::Emit(wire::load(GuestGeneration(state.generation)))
    }

    /// The load bucket's burst and rate: the policy's, but at least one
    /// each, so the latest document is always reported.
    fn load_pace(&self) -> (u32, u32) {
        (self.policy.burst.max(1), self.policy.per_second.max(1))
    }

    /// The core hands the waiting `Load` to the app: the document current
    /// now, if the guest is open.
    pub fn deliver_load(&self) -> Option<GuestGeneration> {
        let mut state = self.state();
        state.load_waiting = false;
        state.load_owed = false;
        (state.open && state.generation != 0).then_some(GuestGeneration(state.generation))
    }

    /// [`admit`](Self::admit) for a message the relay forwarded, and the
    /// event payload to hand the engine once admitted. Platforms call this
    /// at their first host-side boundary and queue only what it returns.
    #[allow(clippy::too_many_arguments)]
    pub fn admit_message(
        &self,
        now: Duration,
        generation: GuestGeneration,
        data: String,
        focused: bool,
        activated: Option<bool>,
        channel: GuestChannelKind,
    ) -> Result<crate::EventPayload, GuestRejection> {
        self.admit(now, generation, data.len())?;
        Ok(wire::message(generation, data, focused, activated, channel))
    }

    /// The core hands an admitted message of `generation` to the app:
    /// whether it is still current (else it is dropped). Releases its place
    /// in the pending queue either way.
    pub fn deliver(&self, generation: GuestGeneration) -> bool {
        let mut state = self.state();
        state.pending = state.pending.saturating_sub(1);
        let live = state.open && generation.0 != 0 && generation.0 == state.generation;
        if live {
            state.counts.delivered += 1;
        } else {
            state.counts.dropped += 1;
        }
        live
    }

    /// Whether the app may send `bytes` bytes to `generation` now.
    pub fn check_post(
        &self,
        generation: GuestGeneration,
        bytes: usize,
    ) -> Result<(), GuestPostError> {
        let mut state = self.state();
        if !state.open {
            return Err(GuestPostError::Closed);
        }
        if generation.0 == 0 || generation.0 != state.generation {
            return Err(GuestPostError::Stale);
        }
        if bytes > self.policy.max_message_bytes {
            return Err(GuestPostError::TooLarge);
        }
        state.counts.posted += 1;
        Ok(())
    }

    /// Messages admitted and not yet delivered or dropped.
    pub fn pending(&self) -> usize {
        self.state().pending
    }

    /// What the boundary saw so far.
    pub fn counts(&self) -> GuestCounts {
        self.state().counts
    }
}

/// A guest event as the platform reports it to the core: one
/// `EventKind::Message` payload with a `guest` field. These build and read
/// it on both sides.
#[doc(hidden)]
pub mod wire {
    use super::{GuestChannelKind, GuestGeneration, GuestTermination};
    use crate::{EventPayload, PayloadValue};

    fn generation(g: GuestGeneration) -> PayloadValue {
        // Generations stay far below 2^53.
        PayloadValue::Number(g.get() as f64)
    }

    /// A guest document loaded.
    pub fn load(g: GuestGeneration) -> EventPayload {
        EventPayload::Map(vec![
            ("guest", PayloadValue::Str("load".into())),
            ("generation", generation(g)),
        ])
    }

    /// An admitted message. Activation counts only with the focus; `None`:
    /// the platform cannot measure it.
    pub fn message(
        g: GuestGeneration,
        data: String,
        focused: bool,
        activated: Option<bool>,
        channel: GuestChannelKind,
    ) -> EventPayload {
        let activated = activated.map_or(PayloadValue::Null, |a| PayloadValue::Bool(focused && a));
        EventPayload::Map(vec![
            ("guest", PayloadValue::Str("message".into())),
            ("generation", generation(g)),
            ("data", PayloadValue::Str(data)),
            ("focused", PayloadValue::Bool(focused)),
            ("activated", activated),
            ("channel", PayloadValue::Str(channel.as_str().into())),
        ])
    }

    /// The guest stopped.
    pub fn terminated(g: Option<GuestGeneration>, reason: &GuestTermination) -> EventPayload {
        let reason = match reason {
            GuestTermination::Unsupported => "unsupported",
            GuestTermination::Denied => "denied",
            GuestTermination::Crashed => "crashed",
            GuestTermination::HostNavigation => "host-navigation",
        };
        EventPayload::Map(vec![
            ("guest", PayloadValue::Str("terminated".into())),
            ("generation", g.map_or(PayloadValue::Null, generation)),
            ("reason", PayloadValue::Str(reason.into())),
        ])
    }

    fn field<'a>(p: &'a EventPayload, key: &str) -> Option<&'a PayloadValue> {
        match p {
            EventPayload::Map(fields) => fields.iter().find(|(k, _)| *k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    pub(crate) fn str_field<'a>(p: &'a EventPayload, key: &str) -> Option<&'a str> {
        match field(p, key)? {
            PayloadValue::Str(s) => Some(s),
            _ => None,
        }
    }

    pub(crate) fn bool_field(p: &EventPayload, key: &str) -> bool {
        matches!(field(p, key), Some(PayloadValue::Bool(true)))
    }

    /// A message's activation: `None` where the platform cannot measure it.
    pub(crate) fn activation_field(p: &EventPayload) -> Option<bool> {
        match field(p, "activated")? {
            PayloadValue::Bool(a) => Some(*a && bool_field(p, "focused")),
            _ => None,
        }
    }

    pub(crate) fn generation_field(p: &EventPayload) -> Option<GuestGeneration> {
        match field(p, "generation")? {
            PayloadValue::Number(n) if *n >= 1.0 && n.fract() == 0.0 && *n < 9.0e15 => {
                Some(GuestGeneration::from_raw(*n as u64))
            }
            _ => None,
        }
    }

    pub(crate) fn termination(name: &str) -> Option<GuestTermination> {
        Some(match name {
            "unsupported" => GuestTermination::Unsupported,
            "denied" => GuestTermination::Denied,
            "crashed" => GuestTermination::Crashed,
            "host-navigation" => GuestTermination::HostNavigation,
            _ => return None,
        })
    }
}

/// NSH's relay: the trusted script of a guest's outer document, which the
/// web and Linux backends run (`guest_relay.js`). It defines
/// `nshGuestRelay(frame, config, host)`.
pub const RELAY_SCRIPT: &str = include_str!("guest_relay.js");

/// Whether `url` is a document URL a guest may load: absolute `http:` or
/// `https:` with a host.
pub fn is_guest_url(url: &str) -> bool {
    let lower = url.trim_start().to_ascii_lowercase();
    let rest = if let Some(rest) = lower.strip_prefix("https://") {
        rest
    } else if let Some(rest) = lower.strip_prefix("http://") {
        rest
    } else {
        return false;
    };
    // A host must follow (not `http:///path` or `http://?x`), and no
    // whitespace or control characters anywhere.
    !rest.is_empty()
        && !rest.starts_with(['/', '?', '#', '@'])
        && !url.chars().any(|c| c.is_control() || c.is_whitespace())
}

/// A handle on a mounted guest
/// ([`SandboxedGuest::guest_ref`](crate::element::SandboxedGuest::guest_ref)):
/// replies and notifications to its current document.
#[derive(Clone)]
pub struct GuestRef {
    pub(crate) element: crate::element::ElementRef,
    pub(crate) channel: std::rc::Rc<std::cell::RefCell<Option<Arc<GuestChannel>>>>,
}

impl GuestRef {
    /// Sends `message` (JSON text) to the guest document `generation` on
    /// its document port. Refused when that document is no longer current,
    /// the guest is closed or the message is over the size cap; the
    /// platform checks the generation again when it sends, so a navigation
    /// that starts in between drops it too.
    pub fn post(
        &self,
        generation: GuestGeneration,
        message: impl Into<String>,
    ) -> Result<(), GuestPostError> {
        let message = message.into();
        let channel = self
            .channel
            .borrow()
            .clone()
            .ok_or(GuestPostError::Closed)?;
        if self.element.node().is_none() {
            return Err(GuestPostError::Closed);
        }
        channel.check_post(generation, message.len())?;
        self.element.send(crate::Command::GuestPost {
            generation: generation.get(),
            data: message.into(),
        });
        Ok(())
    }

    /// The current document's generation, once one has loaded.
    pub fn current(&self) -> Option<GuestGeneration> {
        self.channel.borrow().as_ref()?.current()
    }

    /// The counts of the guest's boundary (tests, diagnostics).
    pub fn counts(&self) -> Option<GuestCounts> {
        Some(self.channel.borrow().as_ref()?.counts())
    }

    /// The channel of the guest it is on.
    #[doc(hidden)]
    pub fn channel(&self) -> Option<Arc<GuestChannel>> {
        self.channel.borrow().clone()
    }
}

#[cfg(test)]
mod tests;
