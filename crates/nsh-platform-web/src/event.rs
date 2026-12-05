//! The payloads of the page's events (`nsh_event`): the JSON object
//! `web/nsh.js` sends with an event, as the core's [`EventPayload`].
//!
//! Depends on nothing of the browser: `tests/text` builds it on the host.

use std::{cell::RefCell, collections::HashSet};

use nsh_core::{
    EventKind, EventPayload, PayloadValue, Points,
    geometry::{DevicePixels, point, size},
};

/// A paste as `nsh_paste` gets it: `value`, the JSON `{ textBytes,
/// htmlBytes, files: [{ name, type, size }], uris, dropped: { text, html,
/// files, uris } }` `web/nsh.js` makes of
/// one `paste` event's `clipboardData`, and `bytes`: its plain text and its
/// HTML as UTF-8, then the files' bytes, one after the other. The flavors
/// stay as the browser gave them, together (the HTML untrusted, unread
/// here); either one past its limit ([`nsh_core::PasteEvent::TEXT_LIMIT`],
/// [`nsh_core::PasteEvent::HTML_LIMIT`]) is dropped before it is copied, as
/// are files and URLs past theirs, and `dropped` (what the page left out
/// already, then what was left out here) says so. A size that is not a
/// whole number, or runs past `bytes`, ends the paste there: what follows
/// it is left out.
pub(crate) fn paste(value: &serde_json::Value, bytes: &[u8]) -> nsh_core::PasteEvent {
    use nsh_core::PasteEvent;
    let text = |v: &serde_json::Value, k: &str| {
        v.get(k)
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_owned()
    };
    let mut paste = PasteEvent::default();
    paste.plain = value.get("plain").and_then(|v| v.as_bool()) == Some(true);
    // What the page left out already.
    let reported = value.get("dropped");
    let flag = |k: &str| reported.and_then(|d| d.get(k)).and_then(|v| v.as_bool()) == Some(true);
    let count = |k: &str| {
        reported
            .and_then(|d| d.get(k))
            .and_then(|v| v.as_u64())
            // Past `usize` (4 Gi on wasm32): as many as it holds, never none.
            .map_or(0, |n| usize::try_from(n).unwrap_or(usize::MAX))
    };
    paste.dropped.text = flag("text");
    paste.dropped.html = flag("html");
    paste.dropped.files = count("files");
    paste.dropped.uris = count("uris");
    paste.uris = value
        .get("uris")
        .and_then(|u| u.as_array())
        .into_iter()
        .flatten()
        .filter_map(|u| u.as_str().map(str::to_owned))
        .collect();
    paste.bound_uris();
    let mut rest = bytes;
    let Some(plain) = flavor(value, &mut rest, "textBytes") else {
        return paste;
    };
    match bounded(plain, PasteEvent::TEXT_LIMIT) {
        Some(plain) => paste.text = plain,
        None => paste.dropped.text = true,
    }
    let Some(html) = flavor(value, &mut rest, "htmlBytes") else {
        return paste;
    };
    match bounded(html, PasteEvent::HTML_LIMIT) {
        Some(html) => paste.html = html,
        None => paste.dropped.html = true,
    }
    let files = value.get("files").and_then(|f| f.as_array());
    let mut file_bytes = 0usize;
    for (index, file) in files.into_iter().flatten().enumerate() {
        let Some(part) = file.get("size").and_then(|size| take(&mut rest, size)) else {
            break;
        };
        file_bytes = file_bytes.saturating_add(part.len());
        if index >= PasteEvent::FILES_LIMIT || file_bytes > PasteEvent::FILE_BYTES_LIMIT {
            // This file and those after it: the page sent more than it may.
            paste.dropped.files = paste
                .dropped
                .files
                .saturating_add(files.map_or(0, Vec::len) - index);
            break;
        }
        paste.files.push(nsh_core::PastedFile::new(
            text(file, "name"),
            text(file, "type"),
            part.to_vec(),
        ));
    }
    paste
}

/// The flavor `value` gives the size of under `key`, taken from `rest`:
/// empty when it gives none, `None` when the size is bad. Invalid UTF-8
/// (which `nsh.js`'s encoder never makes) is an empty flavor.
fn flavor<'a>(value: &serde_json::Value, rest: &mut &'a [u8], key: &str) -> Option<&'a str> {
    match value.get(key) {
        None => Some(""),
        Some(size) => take(rest, size).map(|b| std::str::from_utf8(b).unwrap_or_default()),
    }
}

/// The first `size` bytes of `rest`, which keeps what follows: `None` when
/// `size` is no whole number or `rest` is shorter. Measured in `u64`, so a
/// size past 32 bits never wraps on wasm32.
fn take<'a>(rest: &mut &'a [u8], size: &serde_json::Value) -> Option<&'a [u8]> {
    let size = size.as_u64()?;
    if size > rest.len() as u64 {
        return None;
    }
    let (part, after) = rest.split_at(usize::try_from(size).ok()?);
    *rest = after;
    Some(part)
}

/// `text` as an owned string, or `None` when it is longer than `limit`
/// UTF-16 code units.
fn bounded(text: &str, limit: usize) -> Option<String> {
    nsh_core::PasteEvent::flavor_fits(text, limit).then(|| text.to_owned())
}

/// `value`, the JSON payload of a `kind` event, as the core takes it.
/// `None` when the payload names something this build does not know, such as
/// a mouse button's name it cannot report: the event is dropped rather than
/// reported as another one.
pub(crate) fn payload(kind: EventKind, value: serde_json::Value) -> Option<EventPayload> {
    let num = |k: &str| value.get(k).and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
    let text = |k: &str| {
        value
            .get(k)
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_owned()
    };
    let payload = match kind {
        EventKind::ScrollEnd
        | EventKind::ScrollDragStart
        | EventKind::ScrollDragEnd
        | EventKind::MomentumStart
        | EventKind::MomentumEnd => EventPayload::Scroll(point(Points(num("x")), Points(num("y")))),
        // A video's and a web view's loads carry more than an image's.
        EventKind::Load if value.get("duration").is_none() && value.get("url").is_none() => {
            // `naturalWidth` / `naturalHeight`: whole pixels.
            EventPayload::Image(size(
                DevicePixels(num("width") as i32),
                DevicePixels(num("height") as i32),
            ))
        }
        EventKind::Error => EventPayload::Error {
            message: text("message"),
        },
        // `{ position, pagePosition, modifiers, pressedButton }`, as handlers
        // get it.
        EventKind::MouseEnter | EventKind::MouseLeave | EventKind::MouseMove => {
            let (position, page_position, modifiers) = pointer_at(&value);
            let pressed_button = value
                .get("pressedButton")
                .and_then(|v| v.as_str())
                .and_then(mouse_button);
            EventPayload::Mouse(nsh_core::MouseEvent::new(
                position,
                page_position,
                modifiers,
                pressed_button,
            ))
        }
        // `{ position, pagePosition, delta, phase, modifiers }`, as
        // handlers get it.
        EventKind::Pinch => {
            let (position, page_position, modifiers) = pointer_at(&value);
            EventPayload::Pinch(nsh_core::PinchEvent::new(
                position,
                page_position,
                nsh_core::geometry::Percentage(num("delta")),
                nsh_core::PinchPhase::from_name(&text("phase")).unwrap_or_default(),
                modifiers,
            ))
        }
        // `{ position, pagePosition, delta, deltaMode, modifiers }`, as
        // handlers get it.
        EventKind::Wheel => {
            let (position, page_position, modifiers) = pointer_at(&value);
            let d = |c: &str| {
                value
                    .get("delta")
                    .and_then(|p| p.get(c))
                    .and_then(|v| v.as_f64())
                    .unwrap_or(0.0) as f32
            };
            let (dx, dy) = (d("x"), d("y"));
            let delta = if value.get("deltaMode").and_then(|v| v.as_str()) == Some("lines") {
                nsh_core::WheelDelta::Lines(point(dx, dy))
            } else {
                nsh_core::WheelDelta::Points(point(Points(dx), Points(dy)))
            };
            EventPayload::Wheel(nsh_core::WheelEvent::new(
                position,
                page_position,
                delta,
                modifiers,
            ))
        }
        // `{ position, pagePosition, modifiers, button }`, as handlers get
        // it.
        EventKind::MouseUp => {
            let (position, page_position, modifiers) = pointer_at(&value);
            EventPayload::Mouse(nsh_core::MouseEvent::released(
                position,
                page_position,
                modifiers,
                // A keyboard or scripted release names no button; the
                // primary one is the release that `onPressUp` pairs with. A
                // name this build does not know is no release to report: the
                // `?` drops the event instead of reading it as the primary
                // button.
                match value.get("button").and_then(|v| v.as_str()) {
                    None => nsh_core::MouseButton::Left,
                    Some(name) => mouse_button(name)?,
                },
            ))
        }
        EventKind::ContextMenu
        | EventKind::Press
        | EventKind::LongPress
        | EventKind::PressDown
        | EventKind::PressUp
            if kind == EventKind::ContextMenu || value.get("pagePosition").is_some() =>
        {
            // `{ position, pagePosition, modifiers }` (presses: and
            // `clicks`; a context menu: and `pointerType`), as handlers get
            // it.
            let (position, page_position, modifiers) = pointer_at(&value);
            if kind != EventKind::ContextMenu {
                EventPayload::Press(nsh_core::PressEvent {
                    position,
                    page_position,
                    modifiers,
                    clicks: (num("clicks") as u32).max(1),
                })
            } else {
                EventPayload::ContextMenu(nsh_core::ContextMenuEvent::new(
                    position,
                    page_position,
                    modifiers,
                    // `null`: the keyboard or an assistive technology.
                    value
                        .get("pointerType")
                        .and_then(|v| v.as_str())
                        .and_then(nsh_core::PointerType::from_name),
                ))
            }
        }
        EventKind::ChangeText => {
            let text = text("text");
            let count = num("count") as u32;
            if let Some(previous) = value.get("previous").and_then(|value| value.as_str()) {
                EventPayload::TextEdit {
                    previous: previous.to_owned(),
                    text,
                    count,
                }
            } else {
                EventPayload::Text { text, count }
            }
        }
        EventKind::SubmitEditing => EventPayload::Text {
            text: text("text"),
            count: num("count") as u32,
        },
        // `{ bounds: { origin, size } }`, as handlers get it.
        EventKind::CaretMove => {
            let caret = value.get("bounds");
            let n = |part: &str, c: &str| {
                caret
                    .and_then(|v| v.get(part))
                    .and_then(|v| v.get(c))
                    .and_then(|v| v.as_f64())
                    .unwrap_or(0.0) as f32
            };
            EventPayload::caret(nsh_core::Bounds {
                origin: point(Points(n("origin", "x")), Points(n("origin", "y"))),
                size: size(Points(n("size", "width")), Points(n("size", "height"))),
            })
        }
        // `{ id, event, ... }`: what a sound or a player reported
        // (`nsh.js`'s `audioEvent`; durations and positions in seconds).
        EventKind::Audio => audio_payload(&value),
        EventKind::Host => EventPayload::Json(value),
        EventKind::KeyCommand => {
            let id = u32::try_from(value.get("id")?.as_u64()?).ok()?;
            let code = value.get("code").and_then(|v| v.as_str()).unwrap_or("");
            EventPayload::key_command(id, code)
        }
        _ => match &value {
            // Every field goes through: a key the page sends is one the
            // event declares (`onOpenUrl`'s `opened`, `onRequestClose`'s
            // `reason`, ...), and a list of known keys here would drop
            // the next one added to `nsh.js`.
            serde_json::Value::Object(map) => EventPayload::Map(
                map.iter()
                    .filter_map(|(k, v)| {
                        let v = match v {
                            serde_json::Value::Number(n) => {
                                PayloadValue::Number(n.as_f64().unwrap_or(0.0))
                            }
                            serde_json::Value::Bool(b) => PayloadValue::Bool(*b),
                            serde_json::Value::String(s) => PayloadValue::Str(s.clone()),
                            _ => return None,
                        };
                        Some((key(k), v))
                    })
                    .collect(),
            ),
            _ => EventPayload::None,
        },
    };
    Some(payload)
}

/// `name` as the static payload key the core takes: each distinct key is
/// allocated once and kept, a handful of names `nsh.js` uses.
fn key(name: &str) -> &'static str {
    thread_local! {
        static KEYS: RefCell<HashSet<&'static str>> = RefCell::new(HashSet::new());
    }
    KEYS.with(|keys| {
        let mut keys = keys.borrow_mut();
        if let Some(key) = keys.get(name) {
            return *key;
        }
        let key: &'static str = Box::leak(name.into());
        keys.insert(key);
        key
    })
}

/// The pointer of a mouse or press payload: its `position`, `pagePosition`
/// and `modifiers`.
fn pointer_at(
    value: &serde_json::Value,
) -> (
    nsh_core::Point<Points>,
    nsh_core::Point<Points>,
    nsh_core::keymap::Modifiers,
) {
    let at = |k: &str| {
        let p = value.get(k);
        let n = |c: &str| {
            p.and_then(|p| p.get(c))
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0) as f32
        };
        point(Points(n("x")), Points(n("y")))
    };
    let flag = |k: &str| {
        value
            .get("modifiers")
            .and_then(|m| m.get(k))
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
    };
    let modifiers = nsh_core::keymap::Modifiers {
        ctrl: flag("control"),
        alt: flag("alt"),
        shift: flag("shift"),
        cmd: flag("platform"),
    };
    (at("position"), at("pagePosition"), modifiers)
}

/// The button a mouse payload's `pressedButton` names (`nsh.js` names the
/// first of the DOM's `buttons` bits held).
fn mouse_button(name: &str) -> Option<nsh_core::MouseButton> {
    Some(match name {
        "left" => nsh_core::MouseButton::Left,
        "right" => nsh_core::MouseButton::Right,
        "middle" => nsh_core::MouseButton::Middle,
        "back" => nsh_core::MouseButton::Back,
        "forward" => nsh_core::MouseButton::Forward,
        _ => return None,
    })
}

/// The payload of an `onAudio` event: `{ id, event, duration?, position?,
/// bytes?, truncated?, buffering?, error?, message? }`.
fn audio_payload(value: &serde_json::Value) -> EventPayload {
    use std::time::Duration;

    use nsh_core::audio::{AudioError, AudioEvent as E};
    let seconds = |k: &str| {
        value
            .get(k)
            .and_then(|v| v.as_f64())
            // `try_`: a time too large for a `Duration` is no time, not a
            // panic.
            .and_then(|s| Duration::try_from_secs_f64(s).ok())
    };
    let id = value.get("id").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
    let name = value.get("event").and_then(|v| v.as_str()).unwrap_or("");
    let event = match name {
        "loaded" => E::Loaded {
            duration: seconds("duration").unwrap_or_default(),
            bytes: value.get("bytes").and_then(|v| v.as_u64()).unwrap_or(0),
            truncated: value
                .get("truncated")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
        },
        // `duration` is absent for a live stream (Infinity).
        "load" => E::Load {
            duration: seconds("duration"),
        },
        "playing" => E::Playing,
        "paused" => E::Paused,
        "progress" => E::Progress {
            position: seconds("position").unwrap_or_default(),
            duration: seconds("duration"),
        },
        "buffer" => E::Buffer {
            buffering: value
                .get("buffering")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
        },
        "ended" => E::Ended,
        "failed" => E::Failed {
            error: value
                .get("error")
                .and_then(|v| v.as_str())
                .and_then(AudioError::from_name)
                .unwrap_or(AudioError::Failed),
            message: value
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_owned(),
        },
        _ => return EventPayload::None,
    };
    EventPayload::Audio { id, event }
}
