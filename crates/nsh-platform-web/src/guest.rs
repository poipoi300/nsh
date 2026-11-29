//! Sandboxed guests (`nsh_core::guest`) on the web: NSH's relay in
//! `web/nsh.js` (the same script as `nsh_core::guest::RELAY_SCRIPT`) loads a
//! guest in its view's `<iframe>` as an opaque sandboxed `credentialless`
//! document (never `allow-same-origin`, popups, top navigation, modals or
//! downloads), accepts messages only from the port it gave the current
//! document, and binds replies to that port. The web attests no activation
//! (the relay sees only the app page's) and takes no window messages (they
//! name no document). This is the boundary the relay forwards to
//! ([`crate::nsh_guest_message`], [`crate::nsh_guest_load`]): the core's
//! ingress gate runs on the message's length before its bytes are read,
//! nothing is queued for the engine unless it was admitted, and loads are
//! paced by the channel's load bucket (a held-back one goes out from a
//! later pump: [`due_loads`]).

use std::{cell::RefCell, sync::Arc, time::Duration};

use nsh_core::{
    EventPayload,
    guest::{GuestChannel, GuestChannelKind, GuestGeneration, GuestLoad, GuestTermination, wire},
    time::Instant,
};
use rustc_hash::FxHashMap;

/// A mounted guest: its channel, and when its held-back `Load` is due.
struct Guest {
    channel: Arc<GuestChannel>,
    load_due: Option<Duration>,
}

thread_local! {
    /// The mounted guests, by view.
    static GUESTS: RefCell<FxHashMap<u32, Guest>> = RefCell::default();
    /// The boundary's clock.
    static START: Instant = Instant::now();
}

/// Flags of a forwarded message (`nsh_guest_message`): the guest's frame
/// had the focus.
pub(crate) const FOCUSED: u32 = 1;

fn now() -> Duration {
    START.with(|start| start.elapsed())
}

/// View `id` shows the guest of `channel`.
pub(crate) fn register(id: u32, channel: &Arc<GuestChannel>) {
    let guest = Guest {
        channel: channel.clone(),
        load_due: None,
    };
    GUESTS.with(|g| g.borrow_mut().insert(id, guest));
}

/// View `id` was deleted: its guest is closed.
pub(crate) fn forget(id: u32) {
    if let Some(guest) = GUESTS.with(|g| g.borrow_mut().remove(&id)) {
        guest.channel.close();
    }
}

fn channel(id: u32) -> Option<Arc<GuestChannel>> {
    GUESTS.with(|g| g.borrow().get(&id).map(|guest| guest.channel.clone()))
}

fn generation(raw: f64) -> Option<GuestGeneration> {
    (raw >= 1.0 && raw.fract() == 0.0 && raw < 9.0e15)
        .then(|| GuestGeneration::from_raw(raw as u64))
}

/// `nsh.js` refused view `id`'s guest before loading it: closed, and the
/// event saying why.
pub(crate) fn unsupported(id: u32) -> Option<EventPayload> {
    let channel = channel(id)?;
    if !channel.is_open() {
        return None;
    }
    channel.close();
    Some(wire::terminated(None, &GuestTermination::Unsupported))
}

/// What to do with a guest's load verdict: the payload to hand on now; a
/// held-back one is remembered for [`due_loads`].
fn settle(id: u32, verdict: GuestLoad, at: Duration) -> Option<EventPayload> {
    let due = match &verdict {
        GuestLoad::Later(wait) => Some(at + *wait),
        _ => None,
    };
    GUESTS.with(|g| {
        if let Some(guest) = g.borrow_mut().get_mut(&id) {
            guest.load_due = due;
        }
    });
    match verdict {
        GuestLoad::Emit(payload) => Some(payload),
        _ => None,
    }
}

/// The relay of view `id` numbered a newly loaded document `raw`: it
/// becomes current if it is newer, and its `Load` is handed on now if the
/// load bucket allows (else from a later pump, [`due_loads`]).
pub(crate) fn load(id: u32, raw: f64) -> Option<EventPayload> {
    let channel = channel(id)?;
    let generation = generation(raw)?;
    if !channel.begin(generation) {
        return None;
    }
    let at = now();
    settle(id, channel.admit_load(at, generation), at)
}

/// The held-back loads now due, by view.
pub(crate) fn due_loads() -> Vec<(u32, EventPayload)> {
    let at = now();
    let due: Vec<(u32, Arc<GuestChannel>)> = GUESTS.with(|g| {
        g.borrow()
            .iter()
            .filter(|(_, guest)| guest.load_due.is_some_and(|due| due <= at))
            .map(|(id, guest)| (*id, guest.channel.clone()))
            .collect()
    });
    due.into_iter()
        .filter_map(|(id, channel)| Some((id, settle(id, channel.flush_load(at), at)?)))
        .collect()
}

/// When the next held-back load is due.
pub(crate) fn next_load() -> Option<Instant> {
    let due = GUESTS.with(|g| g.borrow().values().filter_map(|guest| guest.load_due).min())?;
    Some(START.with(|start| *start + due))
}

/// A message of `len` bytes the relay of view `id` forwarded from the port
/// of document `raw`: checked by the gate before `text` reads it (`None`:
/// not UTF-8, dropped), and the event to hand the engine once admitted.
pub(crate) fn message(
    id: u32,
    raw: f64,
    flags: u32,
    len: usize,
    text: impl FnOnce() -> Option<String>,
) -> Option<EventPayload> {
    let channel = channel(id)?;
    let generation = generation(raw)?;
    channel.admit(now(), generation, len).ok()?;
    let Some(text) = text() else {
        channel.cancel();
        return None;
    };
    Some(wire::message(
        generation,
        text,
        flags & FOCUSED != 0,
        None,
        GuestChannelKind::Port,
    ))
}
