//! The payloads of the page's events (`event::payload`): every field
//! `web/nsh.js` sends reaches the core.

use nsh_core::{EventKind, EventPayload, PayloadValue};
use serde_json::json;

use crate::event::payload;

/// The fields of `name`'s payload `value` as the core gets them.
fn fields(name: &str, value: serde_json::Value) -> Vec<(&'static str, PayloadValue)> {
    let kind = EventKind::from_prop(name).unwrap_or_else(|| panic!("{name} is no event"));
    match payload(kind, value).unwrap_or_else(|| panic!("{name}: no payload")) {
        EventPayload::Map(fields) => fields,
        other => panic!("{name}: {other:?}"),
    }
}

fn get(fields: &[(&'static str, PayloadValue)], key: &str) -> Option<PayloadValue> {
    fields
        .iter()
        .find(|(k, _)| *k == key)
        .map(|(_, v)| v.clone())
}

#[test]
fn open_url_reports_whether_the_browser_opened_it() {
    for opened in [true, false] {
        let fields = fields("onOpenUrl", json!({ "id": 3, "opened": opened }));
        assert_eq!(get(&fields, "id"), Some(PayloadValue::Number(3.0)));
        assert_eq!(get(&fields, "opened"), Some(PayloadValue::Bool(opened)));
    }
}

#[test]
fn every_field_the_page_sends_reaches_the_core() {
    // The object payloads `nsh.js` sends, one per event.
    let sent = [
        ("onOpenUrl", json!({ "id": 1, "opened": true })),
        ("onRequestClose", json!({ "reason": "cancel" })),
        (
            "onClipboard",
            json!({ "id": 1, "has": true, "text": "a", "uri": "data:", "width": 2, "height": 3, "files": "" }),
        ),
        (
            "onImageInfo",
            json!({ "id": 1, "width": 2, "height": 3, "error": "failed" }),
        ),
        ("onScreenColor", json!({ "id": 1, "color": "#ff0000" })),
        ("onDialog", json!({ "id": 1, "index": 0 })),
        ("onKeyPress", json!({ "key": "Enter" })),
        ("onSelectionChange", json!({ "start": 1, "end": 2 })),
        (
            "onCompositionChange",
            json!({ "composing": true, "text": "a" }),
        ),
        ("onMessage", json!({ "data": "hi" })),
        (
            "onNavigationStateChange",
            json!({ "url": "https://example.com/", "title": "", "loading": false, "canGoBack": false, "canGoForward": false }),
        ),
        ("onProgress", json!({ "currentTime": 1.5, "duration": 3 })),
        ("onBuffer", json!({ "isBuffering": true })),
        (
            "onLoad",
            json!({ "duration": 3, "width": 640, "height": 360 }),
        ),
    ];
    for (name, value) in sent {
        let got = fields(name, value.clone());
        for key in value.as_object().unwrap().keys() {
            assert!(get(&got, key).is_some(), "{name}'s `{key}` was dropped");
        }
    }
}

#[test]
fn a_field_no_event_sent_before_reaches_the_core_too() {
    // A key added to `nsh.js` needs nothing here.
    let fields = fields("onOpenUrl", json!({ "id": 1, "someFutureKey": "x" }));
    assert_eq!(
        get(&fields, "someFutureKey"),
        Some(PayloadValue::Str("x".into()))
    );
}

#[test]
fn keys_are_kept_once() {
    let first = fields("onOpenUrl", json!({ "opened": true }));
    let second = fields("onOpenUrl", json!({ "opened": false }));
    // The same static key, not one allocated per event.
    assert!(std::ptr::eq(first[0].0, second[0].0));
}

#[test]
fn nested_values_are_left_out() {
    let fields = fields(
        "onOpenUrl",
        json!({ "id": 1, "nested": { "a": 1 }, "list": [1] }),
    );
    assert_eq!(fields.len(), 1);
}

#[test]
fn wheels_reach_the_core_with_their_unit() {
    let sent = |mode: &str| {
        payload(
            EventKind::Wheel,
            json!({
                "position": { "x": 1, "y": 2 },
                "pagePosition": { "x": 11, "y": 12 },
                "delta": { "x": 0, "y": -3 },
                "deltaMode": mode,
                "modifiers": { "control": true, "alt": false, "shift": false, "platform": false },
            }),
        )
    };
    let Some(EventPayload::Wheel(lines)) = sent("lines") else {
        panic!("onWheel carries a wheel");
    };
    assert_eq!(
        lines.delta,
        nsh_core::WheelDelta::Lines(nsh_core::geometry::point(0.0, -3.0))
    );
    assert!(lines.modifiers.ctrl);
    assert_eq!(lines.page_position.x.0, 11.0);
    let Some(EventPayload::Wheel(points)) = sent("points") else {
        panic!("onWheel carries a wheel");
    };
    assert!(points.delta.precise());
    assert_eq!(points.delta.xy(), (0.0, -3.0));
}

#[test]
fn pinches_reach_the_core_with_their_phase() {
    let Some(EventPayload::Pinch(pinch)) = payload(
        EventKind::Pinch,
        json!({
            "position": { "x": 1, "y": 2 },
            "pagePosition": { "x": 11, "y": 12 },
            "delta": 0.25,
            "phase": "start",
            "modifiers": { "control": false, "alt": false, "shift": true, "platform": false },
        }),
    ) else {
        panic!("onPinch carries a pinch");
    };
    assert_eq!(pinch.delta.0, 0.25);
    assert_eq!(pinch.phase, nsh_core::PinchPhase::Start);
    assert_eq!(pinch.page_position.y.0, 12.0);
    assert!(pinch.modifiers.shift);
}

#[test]
fn a_release_reports_its_button_but_not_one_it_cannot_name() {
    use nsh_core::MouseButton;

    let button = |value: serde_json::Value| match payload(EventKind::MouseUp, value) {
        Some(EventPayload::Mouse(event)) => event.button.unwrap(),
        other => panic!("{other:?}"),
    };
    // A keyboard or scripted release names no button: it is the primary one,
    // which `onPressUp` pairs with.
    assert_eq!(button(json!({})), MouseButton::Left);
    assert_eq!(button(json!({ "button": "right" })), MouseButton::Right);
    // A name this build does not know is no release at all; it must not read
    // as the primary button.
    assert!(payload(EventKind::MouseUp, json!({ "button": "side" })).is_none());
}

/// What `nsh.js` sends for a paste of `text` and `html` and files of
/// `sizes`: the JSON and the bytes, text and HTML first.
fn pasted(
    text: &str,
    html: &str,
    files: serde_json::Value,
    file_bytes: &[u8],
) -> (serde_json::Value, Vec<u8>) {
    let mut bytes = text.as_bytes().to_vec();
    bytes.extend_from_slice(html.as_bytes());
    bytes.extend_from_slice(file_bytes);
    let json = json!({
        "textBytes": text.len(), "htmlBytes": html.len(), "files": files, "uris": []
    });
    (json, bytes)
}

#[test]
fn a_plain_paste_is_distinct_from_a_text_only_paste() {
    let (mut json, bytes) = pasted("text", "", json!([]), &[]);
    assert!(!crate::event::paste(&json, &bytes).plain);
    json["plain"] = json!(true);
    let event = crate::event::paste(&json, &bytes);
    assert!(event.plain);
    assert_eq!(event.text, "text");
}

/// One `paste` event's flavors reach the core together, as the browser
/// gave them (`event::paste`): plain text and HTML byte for byte, either
/// empty when the clipboard held none, files cut from the bytes in order.
#[test]
fn a_paste_carries_its_text_and_html_together() {
    use crate::event::paste;

    let html = "<meta charset=\"utf-8\"><div data-t3-context-fragment=\"%7B%7D\"><p>é <b>\"x\"</b></p></div>";
    let (json, bytes) = pasted("é x\r\n\u{1}", html, json!([]), &[]);
    let both = paste(&json, &bytes);
    assert_eq!(
        (both.text.as_str(), both.html.as_str()),
        ("é x\r\n\u{1}", html)
    );
    assert!(both.files.is_empty() && both.uris.is_empty());

    let (json, bytes) = pasted("", html, json!([]), &[]);
    let html_only = paste(&json, &bytes);
    assert_eq!(
        (html_only.text.as_str(), html_only.html.as_str()),
        ("", html)
    );
    let (json, bytes) = pasted("plain", "", json!([]), &[]);
    let text_only = paste(&json, &bytes);
    assert_eq!(
        (text_only.text.as_str(), text_only.html.as_str()),
        ("plain", "")
    );

    let (mut json, bytes) = pasted(
        "a",
        "",
        json!([
            { "name": "a.png", "type": "image/png", "size": 2 },
            { "name": "b.png", "type": "image/png", "size": 1 }
        ]),
        &[1, 2, 3],
    );
    json["uris"] = json!(["file:///tmp/a.png"]);
    let files = paste(&json, &bytes);
    let parts: Vec<_> = files
        .files
        .iter()
        .map(|f| (f.name.as_str(), f.data.clone()))
        .collect();
    assert_eq!(files.text, "a");
    assert_eq!(parts, [("a.png", vec![1, 2]), ("b.png", vec![3])]);
    assert_eq!(files.uris, ["file:///tmp/a.png"]);
}

/// A size that is no whole number, or past the bytes (past 32 bits too,
/// where wasm32's `usize` would wrap it), ends the paste there: no file is
/// made of it, nor of what follows.
#[test]
fn a_paste_part_of_a_bad_size_ends_the_paste() {
    use crate::event::paste;

    let names = |files: &[(&str, serde_json::Value)]| {
        let (json, bytes) = pasted(
            "t",
            "",
            files
                .iter()
                .map(|(name, size)| json!({ "name": name, "type": "image/png", "size": size }))
                .collect(),
            &[0xAA, 0xBB, 0xCC],
        );
        let pasted = paste(&json, &bytes);
        assert_eq!(pasted.text, "t");
        pasted.files.into_iter().map(|f| f.name).collect::<Vec<_>>()
    };
    let two = json!(2);
    for bad in [
        json!((1u64 << 32) + 1),
        json!(1u64 << 32),
        json!(u64::MAX),
        json!(-1),
        json!(1.5),
        json!("1"),
        serde_json::Value::Null,
        json!(4),
    ] {
        assert_eq!(
            names(&[("bad", bad.clone()), ("next", two.clone())]),
            Vec::<String>::new(),
            "{bad}"
        );
        assert_eq!(
            names(&[("ok", json!(1)), ("bad", bad.clone())]),
            ["ok"],
            "{bad}"
        );
    }
    // A file without a size is no file either.
    let (json, bytes) = pasted("t", "", json!([{ "name": "x", "type": "image/png" }]), &[1]);
    assert!(paste(&json, &bytes).files.is_empty());
    // A flavor's size past the bytes or past 32 bits: nothing from there on.
    let bad_text = paste(
        &json!({ "textBytes": (1u64 << 32) + 1, "htmlBytes": 0 }),
        b"abc",
    );
    assert!(bad_text.text.is_empty() && bad_text.html.is_empty());
    let bad_html = paste(&json!({ "textBytes": 1, "htmlBytes": 9 }), b"abc");
    assert_eq!((bad_html.text.as_str(), bad_html.html.as_str()), ("a", ""));
}

/// A flavor past its limit is dropped before it is copied; the other
/// flavor stays. `nsh.js` drops it first with the same limits.
#[test]
fn a_flavor_past_its_limit_is_dropped_and_the_other_kept() {
    use nsh_core::PasteEvent;

    use crate::event::paste;

    let over = "x".repeat(PasteEvent::HTML_LIMIT + 1);
    let (json, bytes) = pasted("kept", &over, json!([]), &[]);
    let html_over = paste(&json, &bytes);
    assert_eq!((html_over.text.as_str(), html_over.html.len()), ("kept", 0));
    assert!(html_over.dropped.html && !html_over.dropped.text);
    let (json, bytes) = pasted(&over, "<b>kept</b>", json!([]), &[]);
    let text_over = paste(&json, &bytes);
    assert_eq!(
        (text_over.text.len(), text_over.html.as_str()),
        (0, "<b>kept</b>")
    );
    assert!(text_over.dropped.text && !text_over.dropped.html);
    drop((json, bytes, over));

    let source = include_str!("../../web/nsh.js");
    let limit = |name: &str| {
        let line = source
            .lines()
            .find(|l| l.starts_with(&format!("const {name} = ")))
            .unwrap_or_else(|| panic!("nsh.js has no {name}"));
        line[name.len() + 9..]
            .trim_end_matches(';')
            .replace('_', "")
            .parse::<usize>()
            .unwrap()
    };
    assert_eq!(limit("PASTE_HTML_LIMIT"), PasteEvent::HTML_LIMIT);
    assert_eq!(limit("PASTE_TEXT_LIMIT"), PasteEvent::TEXT_LIMIT);
    assert_eq!(limit("PASTE_FILES_LIMIT"), PasteEvent::FILES_LIMIT);
    assert_eq!(
        limit("PASTE_FILE_BYTES_LIMIT"),
        PasteEvent::FILE_BYTES_LIMIT
    );
    assert_eq!(limit("PASTE_URIS_LIMIT"), PasteEvent::URIS_LIMIT);
    assert_eq!(limit("PASTE_URI_UNITS_LIMIT"), PasteEvent::URI_UNITS_LIMIT);
}

/// What the page reports it left out reaches the core; files and URLs past
/// their limits that reach `event::paste` anyway are left out there and
/// reported too.
#[test]
fn a_paste_reports_what_was_left_out() {
    use nsh_core::PasteEvent;

    use crate::event::paste;

    let (mut json, bytes) = pasted("", "", json!([]), &[]);
    json["dropped"] = json!({ "text": true, "html": false, "files": 2, "uris": 7 });
    let reported = paste(&json, &bytes);
    assert!(reported.dropped.text && !reported.dropped.html);
    assert_eq!((reported.dropped.files, reported.dropped.uris), (2, 7));
    // Nothing left out: nothing reported, and a bad report is none.
    let (json, bytes) = pasted("t", "", json!([]), &[]);
    assert!(!paste(&json, &bytes).dropped.any());
    let (mut json, bytes) = pasted("t", "", json!([]), &[]);
    json["dropped"] = json!({ "text": "yes", "files": -1 });
    assert!(!paste(&json, &bytes).dropped.any());

    // More files than the limit: the first FILES_LIMIT kept.
    let many: Vec<_> = (0..PasteEvent::FILES_LIMIT + 3)
        .map(|i| json!({ "name": format!("{i}.png"), "type": "image/png", "size": 1 }))
        .collect();
    let (json, bytes) = pasted("", "", many.into(), &[7; PasteEvent::FILES_LIMIT + 3]);
    let files = paste(&json, &bytes);
    assert_eq!(files.files.len(), PasteEvent::FILES_LIMIT);
    assert_eq!(files.dropped.files, 3);
    // More bytes than the limit: the file that crosses it and those after.
    let half = PasteEvent::FILE_BYTES_LIMIT / 2 + 1;
    let (json, bytes) = pasted(
        "",
        "",
        json!([
            { "name": "a", "type": "x", "size": half },
            { "name": "b", "type": "x", "size": half },
            { "name": "c", "type": "x", "size": 1 }
        ]),
        &vec![0; 2 * half + 1],
    );
    let big = paste(&json, &bytes);
    assert_eq!(big.files.len(), 1);
    assert_eq!(big.dropped.files, 2);
    // More URLs than the limit.
    let (mut json, bytes) = pasted("", "", json!([]), &[]);
    json["uris"] = vec!["file:///a"; PasteEvent::URIS_LIMIT + 4].into();
    let uris = paste(&json, &bytes);
    assert_eq!(uris.uris.len(), PasteEvent::URIS_LIMIT);
    assert_eq!(uris.dropped.uris, 4);

    // A count the page reports at the most there is, then more left out
    // here: as many as it holds, not a panic or a count back at zero.
    let many: Vec<_> = (0..PasteEvent::FILES_LIMIT + 1)
        .map(|i| json!({ "name": format!("{i}"), "type": "x", "size": 1 }))
        .collect();
    let (mut json, bytes) = pasted("", "", many.into(), &[7; PasteEvent::FILES_LIMIT + 1]);
    json["uris"] = vec!["file:///a"; PasteEvent::URIS_LIMIT + 1].into();
    json["dropped"] = json!({ "files": u64::MAX, "uris": u64::MAX });
    let most = paste(&json, &bytes);
    assert_eq!(most.files.len(), PasteEvent::FILES_LIMIT);
    assert_eq!(most.uris.len(), PasteEvent::URIS_LIMIT);
    assert_eq!(
        (most.dropped.files, most.dropped.uris),
        (usize::MAX, usize::MAX)
    );
}

#[test]
fn a_view_shortcut_keeps_the_browsers_physical_code() {
    let id = 1_u32 << 31;
    assert_eq!(
        payload(EventKind::KeyCommand, json!({ "id": id, "code": "KeyV" })),
        Some(EventPayload::Map(vec![
            ("id", PayloadValue::Number(f64::from(id))),
            ("code", PayloadValue::Str("KeyV".into())),
        ]))
    );
}
