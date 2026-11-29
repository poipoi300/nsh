//! The ingress gate on a deterministic clock: the times are the arguments.

use std::time::Duration;

use super::*;

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

/// A channel with one loaded document, and its generation.
fn loaded(policy: GuestIngressPolicy) -> (GuestChannel, GuestGeneration) {
    let channel = GuestChannel::new(policy);
    let generation = channel.navigate().unwrap();
    (channel, generation)
}

/// What a platform does at its boundary: queue only what is admitted.
fn feed(
    channel: &GuestChannel,
    queue: &mut Vec<crate::EventPayload>,
    now: Duration,
    generation: GuestGeneration,
    data: String,
) -> Result<(), GuestRejection> {
    let payload = channel.admit_message(
        now,
        generation,
        data,
        true,
        Some(true),
        GuestChannelKind::Port,
    )?;
    queue.push(payload);
    Ok(())
}

#[test]
fn the_size_cap_admits_the_boundary_and_rejects_one_byte_more() {
    let (channel, g) = loaded(GuestIngressPolicy::default());
    let mut queue = Vec::new();
    let max = DEFAULT_MAX_MESSAGE_BYTES;
    assert_eq!(
        feed(&channel, &mut queue, ms(0), g, "a".repeat(max)),
        Ok(())
    );
    assert_eq!(
        feed(&channel, &mut queue, ms(0), g, "a".repeat(max + 1)),
        Err(GuestRejection::TooLarge)
    );
    // UTF-8 bytes, not characters: 2 bytes each, one byte over.
    let wide = "é".repeat(max / 2) + "a";
    assert_eq!(wide.chars().count(), max / 2 + 1);
    assert_eq!(
        feed(&channel, &mut queue, ms(0), g, wide),
        Err(GuestRejection::TooLarge)
    );
    // Only the admitted message reached the queue.
    assert_eq!(queue.len(), 1);
    let counts = channel.counts();
    assert_eq!((counts.admitted, counts.rejected), (1, 2));
    assert_eq!(channel.pending(), 1);
}

#[test]
fn a_flood_is_cut_at_the_burst_and_resumes_after_refill() {
    let policy = GuestIngressPolicy {
        max_pending: usize::MAX,
        ..Default::default()
    };
    let (channel, g) = loaded(policy);
    let mut queue = Vec::new();
    let mut verdicts = Vec::new();
    for _ in 0..100 {
        verdicts.push(feed(&channel, &mut queue, ms(1_000), g, "{}".into()));
    }
    assert!(verdicts[..32].iter().all(Result::is_ok));
    assert!(
        verdicts[32..]
            .iter()
            .all(|v| *v == Err(GuestRejection::RateLimited))
    );
    assert_eq!(queue.len(), 32);
    // 60 per second: one token after 16.67 ms, none at 16 ms.
    assert_eq!(
        feed(&channel, &mut queue, ms(1_016), g, "{}".into()),
        Err(GuestRejection::RateLimited)
    );
    assert_eq!(
        feed(&channel, &mut queue, ms(1_017), g, "{}".into()),
        Ok(())
    );
    assert_eq!(
        feed(&channel, &mut queue, ms(1_017), g, "{}".into()),
        Err(GuestRejection::RateLimited)
    );
    // A full second refills the whole burst, and no more.
    let later: Vec<_> = (0..40)
        .map(|_| feed(&channel, &mut queue, ms(3_000), g, "{}".into()))
        .collect();
    assert_eq!(later.iter().filter(|v| v.is_ok()).count(), 32);
    let counts = channel.counts();
    assert_eq!(counts.admitted as usize, queue.len());
    assert_eq!(counts.admitted, 32 + 1 + 32);
    assert_eq!(counts.rejected, 68 + 2 + 8);
}

#[test]
fn a_clock_going_backwards_never_refills() {
    let policy = GuestIngressPolicy {
        burst: 1,
        per_second: 1,
        ..Default::default()
    };
    let (channel, g) = loaded(policy);
    assert_eq!(channel.admit(ms(5_000), g, 2), Ok(()));
    assert_eq!(channel.admit(ms(0), g, 2), Err(GuestRejection::RateLimited));
    assert_eq!(
        channel.admit(ms(5_999), g, 2),
        Err(GuestRejection::RateLimited)
    );
    channel.deliver(g);
    assert_eq!(channel.admit(ms(6_000), g, 2), Ok(()));
}

#[test]
fn the_pending_queue_is_bounded_until_the_app_handles_messages() {
    let (channel, g) = loaded(GuestIngressPolicy::default());
    let mut queue = Vec::new();
    for _ in 0..16 {
        feed(&channel, &mut queue, ms(0), g, "{}".into()).unwrap();
    }
    assert_eq!(
        feed(&channel, &mut queue, ms(0), g, "{}".into()),
        Err(GuestRejection::QueueFull)
    );
    // The app handles two: two places free up (tokens remain).
    assert!(channel.deliver(g));
    assert!(channel.deliver(g));
    assert_eq!(feed(&channel, &mut queue, ms(0), g, "{}".into()), Ok(()));
    assert_eq!(feed(&channel, &mut queue, ms(0), g, "{}".into()), Ok(()));
    assert_eq!(
        feed(&channel, &mut queue, ms(0), g, "{}".into()),
        Err(GuestRejection::QueueFull)
    );
    assert_eq!(queue.len(), 18);
    assert_eq!(channel.pending(), 16);
}

#[test]
fn messages_of_an_earlier_document_are_rejected_or_dropped() {
    let (channel, first) = loaded(GuestIngressPolicy::default());
    assert_eq!(channel.admit(ms(0), first, 2), Ok(()));
    // The frame navigates before the app handled it.
    let second = channel.navigate().unwrap();
    assert_ne!(first, second);
    assert!(
        !channel.deliver(first),
        "a late message of the old document is dropped"
    );
    assert_eq!(channel.admit(ms(0), first, 2), Err(GuestRejection::Stale));
    assert_eq!(channel.admit(ms(0), second, 2), Ok(()));
    assert!(channel.deliver(second));
    // No document yet, or a forged zero: stale.
    assert_eq!(
        channel.admit(ms(0), GuestGeneration::from_raw(0), 2),
        Err(GuestRejection::Stale)
    );
    assert_eq!(
        GuestChannel::new(GuestIngressPolicy::default()).admit(ms(0), first, 2),
        Err(GuestRejection::Stale)
    );
    let counts = channel.counts();
    assert_eq!(
        (counts.admitted, counts.delivered, counts.dropped),
        (2, 1, 1)
    );
}

#[test]
fn replies_go_only_to_the_current_document_of_an_open_guest() {
    let (channel, first) = loaded(GuestIngressPolicy::default());
    assert_eq!(channel.check_post(first, 10), Ok(()));
    assert_eq!(
        channel.check_post(first, DEFAULT_MAX_MESSAGE_BYTES + 1),
        Err(GuestPostError::TooLarge)
    );
    let second = channel.navigate().unwrap();
    assert_eq!(channel.check_post(first, 10), Err(GuestPostError::Stale));
    assert_eq!(channel.check_post(second, 10), Ok(()));
    channel.close();
    assert_eq!(channel.check_post(second, 10), Err(GuestPostError::Closed));
    assert_eq!(channel.admit(ms(0), second, 2), Err(GuestRejection::Closed));
    assert_eq!(channel.navigate(), None);
    assert_eq!(channel.current(), None);
    assert_eq!(channel.counts().posted, 2);
}

#[test]
fn relay_numbered_documents_only_move_forward() {
    let channel = GuestChannel::new(GuestIngressPolicy::default());
    assert!(channel.begin(GuestGeneration::from_raw(1)));
    assert!(!channel.begin(GuestGeneration::from_raw(1)));
    assert!(channel.begin(GuestGeneration::from_raw(3)));
    assert!(!channel.begin(GuestGeneration::from_raw(2)));
    assert_eq!(channel.current(), Some(GuestGeneration::from_raw(3)));
}

#[test]
fn only_absolute_http_urls_with_a_host_are_guests() {
    for url in [
        "https://apps.example.com/x?y#z",
        "http://127.0.0.1:8080/",
        "HTTPS://Example.COM",
    ] {
        assert!(is_guest_url(url), "{url}");
    }
    for url in [
        "javascript:alert(1)",
        "data:text/html,hi",
        "file:///etc/passwd",
        "about:blank",
        "blob:https://example.com/1",
        "https://",
        "http:///path",
        "https://?x",
        "https://exa mple.com",
        "https://example.com/\n",
        "ftp://example.com/",
        "//example.com/",
    ] {
        assert!(!is_guest_url(url), "{url}");
    }
}

#[test]
fn the_sandbox_never_grants_same_origin_popups_or_top_navigation() {
    let all = GuestPermissions {
        scripts: true,
        forms: true,
        fullscreen: true,
        clipboard_write: true,
    };
    let sandbox = all.sandbox();
    assert_eq!(sandbox, "allow-scripts allow-forms");
    assert_eq!(all.allow(), "fullscreen; clipboard-write");
    let none = GuestPermissions {
        scripts: false,
        forms: false,
        ..Default::default()
    };
    assert_eq!(none.sandbox(), "");
    assert_eq!(GuestPermissions::default().allow(), "");
}

#[test]
fn activation_never_comes_without_focus() {
    let (channel, g) = loaded(GuestIngressPolicy::default());
    let payload = channel
        .admit_message(
            ms(0),
            g,
            "{}".into(),
            false,
            Some(true),
            GuestChannelKind::Window,
        )
        .unwrap();
    assert_eq!(wire::activation_field(&payload), Some(false));
    assert_eq!(wire::str_field(&payload, "channel"), Some("window"));
    assert_eq!(wire::generation_field(&payload), Some(g));
}

#[test]
fn the_web_runtime_carries_the_relay_unchanged() {
    // `web/nsh.js` ships as one module, so it carries a copy of the relay
    // between markers; this keeps it identical to `RELAY_SCRIPT`. (Off a
    // checkout, as a published crate, there is no copy to check.)
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../nsh-platform-web/web/nsh.js");
    let Ok(runtime) = std::fs::read_to_string(&path) else {
        return;
    };
    let begin = "// BEGIN nsh_core::guest::RELAY_SCRIPT";
    let end = "// END nsh_core::guest::RELAY_SCRIPT";
    let start = runtime
        .find(begin)
        .expect("the relay's start marker in nsh.js");
    let start = start + runtime[start..].find('\n').unwrap() + 1;
    let start = start + runtime[start..].find('\n').unwrap() + 1;
    let stop = runtime.find(end).expect("the relay's end marker in nsh.js");
    assert_eq!(
        &runtime[start..stop],
        RELAY_SCRIPT,
        "nsh.js's relay differs from guest_relay.js: copy it again"
    );
}

fn paced(burst: u32, per_second: u32) -> GuestIngressPolicy {
    GuestIngressPolicy {
        burst,
        per_second,
        max_pending: 4,
        ..GuestIngressPolicy::default()
    }
}

fn load_of(load: GuestLoad) -> Option<GuestGeneration> {
    match load {
        GuestLoad::Emit(payload) => wire::generation_field(&payload),
        _ => None,
    }
}

#[test]
fn a_message_flood_never_holds_back_a_load() {
    let channel = GuestChannel::new(paced(2, 1));
    let g1 = channel.navigate().unwrap();
    assert_eq!(channel.admit(ms(0), g1, 1), Ok(()));
    assert_eq!(channel.admit(ms(0), g1, 1), Ok(()));
    assert_eq!(
        channel.admit(ms(0), g1, 1),
        Err(GuestRejection::RateLimited)
    );
    // Loads have a bucket of their own: the next document is reported.
    let g2 = channel.navigate().unwrap();
    assert_eq!(load_of(channel.admit_load(ms(0), g2)), Some(g2));
}

#[test]
fn loads_are_paced_and_coalesced_and_the_latest_document_is_always_reported() {
    let channel = GuestChannel::new(paced(2, 1));
    let g1 = channel.navigate().unwrap();
    assert_eq!(load_of(channel.admit_load(ms(0), g1)), Some(g1));
    // While that Load waits for the app, newer documents fold into it: the
    // app hears of the current one when it handles it.
    let _g2 = channel.navigate().unwrap();
    let g3 = channel.navigate().unwrap();
    assert_eq!(channel.admit_load(ms(0), g3), GuestLoad::Nothing);
    assert_eq!(channel.deliver_load(), Some(g3));
    let g4 = channel.navigate().unwrap();
    assert_eq!(load_of(channel.admit_load(ms(0), g4)), Some(g4));
    assert_eq!(channel.deliver_load(), Some(g4));
    // The bucket is empty: the Load is owed, not dropped.
    let g5 = channel.navigate().unwrap();
    assert_eq!(channel.admit_load(ms(0), g5), GuestLoad::Later(ms(1000)));
    assert_eq!(channel.flush_load(ms(400)), GuestLoad::Later(ms(600)));
    let g6 = channel.navigate().unwrap();
    assert_eq!(channel.admit_load(ms(500), g6), GuestLoad::Later(ms(500)));
    assert_eq!(load_of(channel.flush_load(ms(1000))), Some(g6));
    assert_eq!(channel.deliver_load(), Some(g6));
    // Nothing more is owed.
    assert_eq!(channel.flush_load(ms(9000)), GuestLoad::Nothing);
    assert_eq!(channel.counts().loads, 3);
    // A stale document's load is not reported.
    assert_eq!(channel.admit_load(ms(9000), g5), GuestLoad::Nothing);
}

#[test]
fn a_closed_guest_owes_no_load() {
    let channel = GuestChannel::new(paced(1, 1));
    let g1 = channel.navigate().unwrap();
    assert!(matches!(channel.admit_load(ms(0), g1), GuestLoad::Emit(_)));
    channel.deliver_load();
    let g2 = channel.navigate().unwrap();
    assert!(matches!(channel.admit_load(ms(0), g2), GuestLoad::Later(_)));
    channel.close();
    assert_eq!(channel.flush_load(ms(5000)), GuestLoad::Nothing);
    assert_eq!(channel.deliver_load(), None);
}

#[test]
fn an_admitted_message_found_unusable_releases_its_place() {
    let channel = GuestChannel::new(GuestIngressPolicy {
        max_pending: 1,
        ..GuestIngressPolicy::default()
    });
    let g = channel.navigate().unwrap();
    assert_eq!(channel.admit(ms(0), g, 4), Ok(()));
    assert_eq!(channel.admit(ms(0), g, 4), Err(GuestRejection::QueueFull));
    channel.cancel();
    assert_eq!(channel.pending(), 0);
    assert_eq!(channel.admit(ms(0), g, 4), Ok(()));
    let counts = channel.counts();
    assert_eq!((counts.admitted, counts.dropped), (2, 1));
}

#[test]
fn activation_a_platform_cannot_measure_is_reported_as_unknown() {
    let (channel, g) = loaded(GuestIngressPolicy::default());
    let payload = channel
        .admit_message(ms(0), g, "{}".into(), true, None, GuestChannelKind::Port)
        .unwrap();
    assert_eq!(wire::activation_field(&payload), None);
    let payload = channel
        .admit_message(
            ms(0),
            g,
            "{}".into(),
            false,
            Some(true),
            GuestChannelKind::Port,
        )
        .unwrap();
    assert_eq!(
        wire::activation_field(&payload),
        Some(false),
        "never without focus"
    );
}

fn us(n: u64) -> Duration {
    Duration::from_micros(n)
}

#[test]
fn sub_millisecond_traffic_still_refills_messages_at_the_rate() {
    // R2-MEDIUM-1: a message every 500 µs for 2 s at 60/s.
    let channel = GuestChannel::new(GuestIngressPolicy {
        burst: 32,
        per_second: 60,
        max_pending: usize::MAX,
        ..GuestIngressPolicy::default()
    });
    let g = channel.navigate().unwrap();
    let mut admitted = 0;
    for i in 0..4000 {
        if channel.admit(us(i * 500), g, 1).is_ok() {
            admitted += 1;
        }
    }
    // The burst, then 60 a second for the 2 s (one token of slack for the
    // millisecond rounding).
    assert!(
        (32 + 119..=32 + 120).contains(&admitted),
        "{admitted} admitted"
    );
}

#[test]
fn sub_millisecond_documents_still_report_a_load_each_second() {
    // R2-MEDIUM-1: a new document every 500 µs for 5 s at 1 load/s; the app
    // handles each Load at once and flushes when told to.
    let channel = GuestChannel::new(paced(2, 1));
    let mut emitted = Vec::new();
    let mut due: Option<Duration> = None;
    for i in 0..10_000u64 {
        let now = us(i * 500);
        let g = channel.navigate().unwrap();
        let mut verdict = channel.admit_load(now, g);
        if !matches!(verdict, GuestLoad::Emit(_)) && due.is_some_and(|at| now >= at) {
            verdict = channel.flush_load(now);
        }
        match verdict {
            GuestLoad::Emit(_) => {
                emitted.push(now);
                due = None;
                channel.deliver_load();
            }
            GuestLoad::Later(wait) => due = due.or(Some(now + wait)),
            GuestLoad::Nothing => {}
        }
    }
    // The burst at once, then about one a second: never a gap much over 1 s.
    assert!(emitted.len() >= 2 + 4, "{emitted:?}");
    for pair in emitted.windows(2) {
        assert!(pair[1] - pair[0] <= ms(1002), "{emitted:?}");
    }
}

#[test]
fn degenerate_policies_are_defined() {
    // No burst: no message, ever; but the latest document is still
    // reported (loads keep a token and a rate of at least one).
    let channel = GuestChannel::new(paced(0, 5));
    let g1 = channel.navigate().unwrap();
    assert_eq!(
        channel.admit(ms(0), g1, 1),
        Err(GuestRejection::RateLimited)
    );
    assert_eq!(
        channel.admit(ms(5000), g1, 1),
        Err(GuestRejection::RateLimited)
    );
    assert!(matches!(channel.admit_load(ms(0), g1), GuestLoad::Emit(_)));
    // No rate: the burst only, ever; loads still come, a second apart.
    let channel = GuestChannel::new(paced(2, 0));
    let g1 = channel.navigate().unwrap();
    assert_eq!(channel.admit(ms(0), g1, 1), Ok(()));
    assert_eq!(channel.admit(ms(0), g1, 1), Ok(()));
    assert_eq!(
        channel.admit(ms(60_000), g1, 1),
        Err(GuestRejection::RateLimited)
    );
    assert!(matches!(channel.admit_load(ms(0), g1), GuestLoad::Emit(_)));
    channel.deliver_load();
    let g2 = channel.navigate().unwrap();
    assert!(matches!(channel.admit_load(ms(0), g2), GuestLoad::Emit(_)));
    channel.deliver_load();
    let g3 = channel.navigate().unwrap();
    assert_eq!(channel.admit_load(ms(0), g3), GuestLoad::Later(ms(1000)));
    assert_eq!(load_of(channel.flush_load(ms(1000))), Some(g3));
}

#[test]
fn the_first_document_is_generation_one() {
    let channel = GuestChannel::new(GuestIngressPolicy::default());
    let first = channel.navigate().unwrap();
    assert!(first.is_first());
    assert!(!channel.navigate().unwrap().is_first());
}

/// The generic cell rate algorithm (virtual scheduling) on whole-millisecond
/// arrivals, in exact integers: a tick is 1 / `per_second` ms, so a message
/// is 1000 ticks apart and the burst tolerates `(burst - 1) * 1000`.
fn gcra(arrivals: &[u64], burst: u64, per_second: u64) -> Vec<bool> {
    let mut theoretical = arrivals[0] * per_second;
    arrivals
        .iter()
        .map(|&at| {
            let at = at * per_second;
            if theoretical > at + (burst - 1) * 1000 {
                return false;
            }
            theoretical = theoretical.max(at) + 1000;
            true
        })
        .collect()
}

#[test]
fn the_bucket_admits_exactly_what_the_cell_rate_algorithm_does() {
    // R3-LOW-3: a full bucket keeps nothing more (what overflows a small
    // burst is lost), as in the reference: never more than it allows.
    let mut seed = 0x2545_f491_u64;
    let mut gap = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % 8
    };
    let random: Vec<u64> = (0..3000)
        .scan(0, |at, _| {
            *at += gap();
            Some(*at)
        })
        .collect();
    let every = |step: u64| (0..2000 / step).map(|i| i * step).collect::<Vec<u64>>();
    for burst in [1u32, 2, 5] {
        for per_second in [1u32, 60, 600, 999] {
            for arrivals in [every(1), every(3), random.clone()] {
                let channel = GuestChannel::new(GuestIngressPolicy {
                    burst,
                    per_second,
                    max_pending: usize::MAX,
                    ..GuestIngressPolicy::default()
                });
                let g = channel.navigate().unwrap();
                let admitted: Vec<bool> = arrivals
                    .iter()
                    .map(|&at| channel.admit(ms(at), g, 1).is_ok())
                    .collect();
                assert_eq!(
                    admitted,
                    gcra(&arrivals, u64::from(burst), u64::from(per_second)),
                    "burst {burst}, {per_second}/s"
                );
            }
        }
    }
    // The reviewer's case: one message a millisecond at a burst of 1 and
    // 999 a second gets 500 a second through (in 1 s: the first, then one
    // every 2 ms).
    let channel = GuestChannel::new(GuestIngressPolicy {
        burst: 1,
        per_second: 999,
        max_pending: usize::MAX,
        ..GuestIngressPolicy::default()
    });
    let g = channel.navigate().unwrap();
    let admitted = (0..1000)
        .filter(|&at| channel.admit(ms(at), g, 1).is_ok())
        .count();
    assert_eq!(admitted, 500);
}
