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
//! talks to the app, and it accepts messages only from the guest's own
//! window. The page talks to the app in one of two ways:
//!
//! - **Document port** (recommended): once each guest document has loaded,
//!   NSH posts the string `"nsh-guest-port"` with a transferred
//!   `MessagePort` to it: from its parent on the web, from the document's
//!   own window on WebKitGTK (NSH's script in the guest's isolated world).
//!   A page takes the first such message whose `source` is `parent` or
//!   `window`. Messages it posts on that port reach the app with that
//!   document's generation, and the app's replies ([`GuestRef::post`]) go
//!   only to that port. A port belongs to one document: a reply can never
//!   reach the document that replaced it.
//! - **Window**: `parent.postMessage(json, "*")`. Accepted from the guest's
//!   window only, stamped with the generation current when the relay
//!   received it ([`GuestChannelKind::Window`]): a message sent just before
//!   a navigation can be attributed to the next document. Replies still go
//!   to the document port only.
//!
//! Every message carries a [`GuestGeneration`] NSH issues per guest
//! document, and the focus and transient user activation the engine
//! measured when NSH received it: nothing the page sends can set them. A
//! new document (a navigation of the guest's frame, a reload), a crash, an
//! unmount or a replacement invalidates the generation; from then on
//! messages of the old one are dropped in both directions. The web numbers
//! a document when it loads, WebKitGTK when it starts (neither engine
//! reports when a frame's navigation starts); until then the old document
//! is current, and its replies still reach only it.
//!
//! Ingress limits ([`GuestIngressPolicy`]) apply at the platform's first
//! host-side boundary, before any message is queued for the engine or its
//! JSON parsed ([`GuestChannel::admit`]): a size cap on the message's UTF-8
//! bytes, a token bucket (burst and sustained rate, on the clock the
//! platform passes) and a bound on the messages delivered but not yet
//! handled. A rejected message is dropped without an event of its own.
//!
//! Only platforms that meet the whole contract show guests
//! ([`sandboxed_guest_available`](crate::element::sandboxed_guest_available),
//! [`crate::platform::Environment::sandboxed_guests`]): the web and Linux
//! with WebKitGTK. Elsewhere the core never hands the guest's URL to the
//! platform and the element reports [`GuestTermination::Unsupported`].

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
    /// Messages accepted in a burst: the token bucket's size (32).
    pub burst: u32,
    /// Messages accepted per second once the burst is spent: the bucket's
    /// refill rate (60).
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
}

/// Which way a guest message came ([`GuestMessage::channel`]).
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuestChannelKind {
    /// The document's own port: its generation is exact.
    Port,
    /// `parent.postMessage` from the guest's window: its generation is the
    /// one current when the relay received it.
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
    /// The guest's frame had the focus when the relay received it.
    pub focused: bool,
    /// The user had just activated the page (a real click or key, the
    /// engine's transient activation) and the guest's frame had the focus.
    /// Synthetic events, other frames and the app's own clicks never set
    /// it.
    pub activated: bool,
    /// Which way it came.
    pub channel: GuestChannelKind,
}

/// Why a guest stopped ([`GuestEvent::Terminated`]).
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuestTermination {
    /// This platform cannot isolate guests: the URL was never loaded.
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
    /// A guest document loaded; its port was offered to it.
    Load {
        /// The document.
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
    counts: GuestCounts,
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
        Self {
            policy,
            state: Mutex::new(State {
                generation: 0,
                open: true,
                bucket: Bucket { tokens, last: None },
                pending: 0,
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
        let capacity = u64::from(self.policy.burst) * TOKEN;
        if let Some(last) = state.bucket.last {
            let elapsed = now.saturating_sub(last);
            // tokens per millisecond = per_second * TOKEN / 1000 = per_second.
            let refill = elapsed
                .as_millis()
                .saturating_mul(u128::from(self.policy.per_second));
            let refill = u64::try_from(refill).unwrap_or(u64::MAX);
            state.bucket.tokens = state.bucket.tokens.saturating_add(refill).min(capacity);
        }
        // A clock that goes backwards does not refill (and does not move
        // the reference back).
        if state.bucket.last.is_none_or(|last| now > last) {
            state.bucket.last = Some(now);
        }
        if state.pending >= self.policy.max_pending {
            return Err(GuestRejection::QueueFull);
        }
        if state.bucket.tokens < TOKEN {
            return Err(GuestRejection::RateLimited);
        }
        state.bucket.tokens -= TOKEN;
        Ok(())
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
        activated: bool,
        channel: GuestChannelKind,
    ) -> Result<crate::EventPayload, GuestRejection> {
        self.admit(now, generation, data.len())?;
        Ok(wire::message(
            generation,
            data,
            focused,
            focused && activated,
            channel,
        ))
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

    /// An admitted message.
    pub fn message(
        g: GuestGeneration,
        data: String,
        focused: bool,
        activated: bool,
        channel: GuestChannelKind,
    ) -> EventPayload {
        EventPayload::Map(vec![
            ("guest", PayloadValue::Str("message".into())),
            ("generation", generation(g)),
            ("data", PayloadValue::Str(data)),
            ("focused", PayloadValue::Bool(focused)),
            ("activated", PayloadValue::Bool(activated)),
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
/// `nshGuestRelay(config, host)`.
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
