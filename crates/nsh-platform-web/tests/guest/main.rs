//! The web backend's guest boundary (`src/guest.rs`), off WebAssembly: the
//! crate itself is empty there (`lib.rs`), so this binary builds the module
//! from its source and drives it as `nsh_data` does, with the frames
//! `nsh.js` sends.

#[path = "../../src/guest.rs"]
#[allow(dead_code, reason = "the wasm-only pump uses the rest")]
mod guest;

use std::sync::Arc;

use nsh_core::guest::{GuestChannel, GuestCounts, GuestIngressPolicy};

/// A guest on view `id` whose messages are at most 8 bytes.
fn mounted(id: u32) -> Arc<GuestChannel> {
    let mut policy = GuestIngressPolicy::default();
    policy.max_message_bytes = 8;
    let channel = Arc::new(GuestChannel::new(policy));
    guest::register(id, &channel);
    channel
}

fn counts(channel: &GuestChannel) -> (u64, u64, u64) {
    let GuestCounts {
        admitted,
        rejected,
        dropped,
        ..
    } = channel.counts();
    (admitted, rejected, dropped)
}

#[test]
fn frames_reach_the_guest_of_their_view() {
    let channel = mounted(2);
    let load = guest::data("load 2 1", &[]).expect("a Load");
    assert_eq!(load.0, 2);
    assert_eq!(channel.current().map(|g| g.get()), Some(1));
    assert_eq!(
        guest::data("message 2 1 1", br#"{"a":1}"#).map(|(id, _)| id),
        Some(2)
    );
    assert_eq!(counts(&channel), (1, 0, 0));
    // No such view, or not a frame NSH sends.
    for (frame, bytes) in [
        ("load 9 1", &b""[..]),
        ("message 2 1", b"{}"),
        ("message 2 1 0 more", b"{}"),
        ("message x 1 0", b"{}"),
        ("message 2 one 0", b"{}"),
        ("load 2 1.5", b""),
        ("other 2", b""),
        ("", b""),
    ] {
        assert!(guest::data(frame, bytes).is_none(), "{frame:?}");
    }
    assert_eq!(counts(&channel), (1, 0, 0));
    assert!(guest::data("unsupported 2", &[]).is_some());
    assert!(!channel.is_open());
    guest::forget(2);
}

#[test]
fn the_gate_runs_on_the_length_before_the_bytes_are_read() {
    let channel = mounted(3);
    guest::data("load 3 1", &[]).expect("a Load");
    // Over the cap and not UTF-8: rejected by the gate (a read would have
    // counted it dropped).
    assert!(guest::data("message 3 1 0", &[0xff; 9]).is_none());
    assert_eq!(counts(&channel), (0, 1, 0));
    // Within the cap and not UTF-8: admitted, read, dropped, never
    // repaired (U+FFFD would be 3 bytes for 1).
    assert!(guest::data("message 3 1 0", &[b'"', 0xff, b'"']).is_none());
    assert_eq!(counts(&channel), (1, 1, 1));
    // The cap exactly.
    assert!(guest::data("message 3 1 0", b"\"123456\"").is_some());
    assert_eq!(counts(&channel), (2, 1, 1));
    guest::forget(3);
}
