//! Sandboxed guests (`nsh_core::guest`) on the web: NSH's relay in
//! `web/nsh.js` (the same script as `nsh_core::guest::RELAY_SCRIPT`) loads a
//! guest in its view's `<iframe>` as an opaque sandboxed document (never
//! `allow-same-origin`, popups, top navigation, modals or downloads),
//! accepts messages only from that frame's window or the port it gave the
//! current document, and binds replies to that port. This is the boundary
//! the relay forwards to ([`crate::nsh_guest_message`]): the core's ingress
//! gate runs on the message's length before its bytes are copied, and
//! nothing is queued for the engine unless it was admitted.

use std::{cell::RefCell, sync::Arc};

use nsh_core::{
    EventPayload,
    guest::{GuestChannel, GuestChannelKind, GuestGeneration, wire},
    time::Instant,
};
use rustc_hash::FxHashMap;

thread_local! {
    /// The mounted guests' channels, by view.
    static GUESTS: RefCell<FxHashMap<u32, Arc<GuestChannel>>> = RefCell::default();
    /// The boundary's clock.
    static START: Instant = Instant::now();
}

/// Flags of a forwarded message (`nsh_guest_message`).
pub(crate) const FOCUSED: u32 = 1;
pub(crate) const ACTIVATED: u32 = 2;
pub(crate) const WINDOW: u32 = 4;

/// View `id` shows the guest of `channel`.
pub(crate) fn register(id: u32, channel: &Arc<GuestChannel>) {
    GUESTS.with(|g| g.borrow_mut().insert(id, channel.clone()));
}

/// View `id` was deleted: its guest is closed.
pub(crate) fn forget(id: u32) {
    if let Some(channel) = GUESTS.with(|g| g.borrow_mut().remove(&id)) {
        channel.close();
    }
}

fn channel(id: u32) -> Option<Arc<GuestChannel>> {
    GUESTS.with(|g| g.borrow().get(&id).cloned())
}

fn generation(raw: f64) -> Option<GuestGeneration> {
    (raw >= 1.0 && raw.fract() == 0.0 && raw < 9.0e15)
        .then(|| GuestGeneration::from_raw(raw as u64))
}

/// The relay of view `id` numbered a newly loaded document `raw`: the event
/// to hand the engine, if it is newer than the current one.
pub(crate) fn load(id: u32, raw: f64) -> Option<EventPayload> {
    let channel = channel(id)?;
    let generation = generation(raw)?;
    channel.begin(generation).then(|| wire::load(generation))
}

/// A message of `len` bytes the relay of view `id` forwarded from document
/// `raw`: checked by the gate before `bytes` copies it, and the event to
/// hand the engine once admitted.
pub(crate) fn message(
    id: u32,
    raw: f64,
    flags: u32,
    len: usize,
    bytes: impl FnOnce() -> String,
) -> Option<EventPayload> {
    let channel = channel(id)?;
    let generation = generation(raw)?;
    let now = START.with(|start| start.elapsed());
    channel.admit(now, generation, len).ok()?;
    let kind = if flags & WINDOW != 0 {
        GuestChannelKind::Window
    } else {
        GuestChannelKind::Port
    };
    let focused = flags & FOCUSED != 0;
    Some(wire::message(
        generation,
        bytes(),
        focused,
        focused && flags & ACTIVATED != 0,
        kind,
    ))
}
