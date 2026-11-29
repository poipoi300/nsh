//! The guest boundary's pure parts: navigation classes, and the relay's
//! messages read from real JavaScriptCore values.

use std::sync::Arc;

use nsh_core::guest::{GuestChannel, GuestChannelKind, GuestConfig, GuestOptions};
use webkit6::javascriptcore;

use super::{Envelope, Malformed, Navigation, classify, document_script, read_envelope};

fn any(_: &str) -> bool {
    true
}

const ID: &str = "0123456789abcdef0123456789abcdef";

#[test]
fn the_outer_document_loads_once_and_only_when_nsh_asked() {
    assert_eq!(classify("about:blank", true, any), Navigation::Outer);
    // Not pending: an about:blank navigation is some frame's own.
    assert_eq!(classify("about:blank", false, any), Navigation::Frame);
    // Pending, but another URL: not NSH's document (a main-frame load of it
    // is stopped as it starts).
    assert_eq!(
        classify("https://evil.example/", true, any),
        Navigation::Frame
    );
}

#[test]
fn frames_load_local_documents_and_granted_http_only() {
    for url in [
        "about:srcdoc",
        "data:text/html,x",
        "blob:null/1",
        "https://cdn.example/x",
        "HTTP://a.example/",
    ] {
        assert_eq!(classify(url, false, any), Navigation::Frame, "{url}");
    }
    for url in [
        "file:///etc/passwd",
        "app-image:1",
        "ftp://x/",
        "javascript:1",
        "https://",
    ] {
        assert_eq!(classify(url, false, any), Navigation::Refused, "{url}");
    }
    let only = |url: &str| url.starts_with("https://apps.example/");
    assert_eq!(
        classify("https://apps.example/a", false, only),
        Navigation::Frame
    );
    assert_eq!(
        classify("https://other.example/", false, only),
        Navigation::Refused
    );
}

fn value(script: &str) -> javascriptcore::Value {
    let context = javascriptcore::Context::new();
    context.evaluate(script).expect("a value")
}

#[test]
fn messages_are_read_field_by_field() {
    let read = |script: &str| read_envelope(&value(&script.replace("ID", ID)), 16);
    assert_eq!(
        read("({t: 'doc', id: 'ID'})"),
        Ok(Envelope::Document(ID.into()))
    );
    assert_eq!(read("({t: 'blank'})"), Ok(Envelope::Blank));
    match read("({t: 'msg', id: 'ID', d: '{\"a\":1}', f: true, a: true, c: 'port'})") {
        Ok(Envelope::Message {
            channel: GuestChannelKind::Port,
            id,
            text,
            focused: true,
            activated: true,
        }) => {
            assert_eq!(id, ID);
            assert_eq!(text.units, 7);
            assert_eq!(text.read().as_deref(), Some("{\"a\":1}"));
        }
        other => panic!("{other:?}"),
    }
    // A window message names the document that offered its port last.
    match read("({t: 'msg', id: 'ID', d: 'x', f: false, a: true, c: 'window'})") {
        Ok(Envelope::Message {
            channel: GuestChannelKind::Window,
            id,
            text,
            focused: false,
            activated: true,
        }) => {
            assert_eq!(id, ID);
            assert_eq!(text.read().as_deref(), Some("x"));
        }
        other => panic!("{other:?}"),
    }
    // Truthy non-booleans are not flags.
    assert!(matches!(
        read("({t: 'msg', id: 'ID', d: 'x', f: 1, a: 'yes', c: 'window'})"),
        Ok(Envelope::Message {
            focused: false,
            activated: false,
            ..
        })
    ));
    for bad in [
        "'a string'",
        "({t: 'doc', id: 'short'})",
        "({t: 'doc', id: 'ID'.toUpperCase()})",
        "({t: 'msg', id: 'ID', d: {}, c: 'window'})",
        "({t: 'msg', id: 'short', d: 'x', c: 'window'})",
        // Every message names its document by id, never by a generation
        // (which the page's world could race).
        "({t: 'msg', g: 1, d: 'x', c: 'port'})",
        "({t: 'msg', g: 1, d: 'x', c: 'window'})",
        "({t: 'msg', id: 'ID', g: 1, d: 'x', c: 'window'})",
        "({t: 'msg', id: 'ID', d: 'x', c: 'other'})",
        "({t: 'other', g: 1})",
        "({g: 1})",
    ] {
        assert_eq!(read(bad), Err(Malformed::Shape), "{bad}");
    }
}

#[test]
fn oversized_text_is_refused_from_its_length_before_it_is_copied() {
    let read = |script: &str| read_envelope(&value(&script.replace("ID", ID)), 16);
    assert!(read("({t: 'msg', id: 'ID', d: 'x'.repeat(16), c: 'window'})").is_ok());
    assert_eq!(
        read("({t: 'msg', id: 'ID', d: 'x'.repeat(17), c: 'window'})"),
        Err(Malformed::TooLarge)
    );
    // Within the UTF-16 length but over in UTF-8 bytes: the host checks
    // the copy's bytes once the gate admitted it.
    match read("({t: 'msg', id: 'ID', d: '\u{e9}'.repeat(16), c: 'window'})") {
        Ok(Envelope::Message { text, .. }) => {
            assert_eq!(text.units, 16);
            assert_eq!(text.read().map(|t| t.len()), Some(32));
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn text_with_lone_surrogates_is_never_read_as_other_text() {
    let script = format!("({{t: 'msg', id: '{ID}', d: 'a\\uD800b', c: 'window'}})");
    match read_envelope(&value(&script), 16) {
        Ok(Envelope::Message { text, .. }) => {
            assert_eq!(text.units, 3);
            assert_eq!(text.read(), None);
        }
        other => panic!("{other:?}"),
    }
}

/// NSH's document script, run in a bare JavaScriptCore context on stubs of
/// the guest's window (a child of the outer document), a port pair that
/// delivers at once and a clock the test moves (`clock`); what it posts to
/// the host lands in `posted`.
fn document_context(burst: u32, per_second: u32) -> javascriptcore::Context {
    let mut options = GuestOptions::default();
    options.ingress.burst = burst;
    options.ingress.per_second = per_second;
    let config = GuestConfig {
        url: "https://guest.example/".into(),
        channel: Arc::new(GuestChannel::new(options.ingress.clone())),
        options,
    };
    let context = javascriptcore::Context::new();
    let stubs = r#"
var clock = 1000, posted = [], guestPort = null;
var performance = { now: () => clock };
var crypto = { getRandomValues: (a) => a };
class TextEncoder { encode(t) { return { length: t.length }; } }
class Document { hasFocus() { return false; } }
class Navigator {}
var UserActivation = undefined;
class Port { postMessage(data) { this.other.onmessage && this.other.onmessage({ data }); } }
class MessageChannel { constructor() { this.port1 = new Port(); this.port2 = new Port(); this.port1.other = this.port2; this.port2.other = this.port1; } }
var document = new Document(), navigator = new Navigator();
var location = { protocol: "https:" };
var top = { postMessage() {} };
var parent = top;
var window = {
  top, parent,
  webkit: { messageHandlers: { nshGuest: { postMessage: (m) => posted.push(m) } } },
  listeners: [],
  addEventListener(type, f) { this.listeners.push(f); },
  removeEventListener() {},
  postMessage(_m, _o, ports) { guestPort = ports[0]; },
};
"#;
    context.evaluate(stubs).expect("stubs");
    context
        .evaluate(&document_script(&config))
        .expect("the document script");
    // The real load hands the page its port.
    context
        .evaluate("window.listeners[0]({ isTrusted: true }); guestPort !== null")
        .expect("load");
    context
}

#[test]
fn a_clock_that_goes_back_credits_the_document_script_nothing() {
    // R3-LOW-3: the burst spent, the clock goes back a second and forward
    // to where it was: no time passed, so no token is due.
    let context = document_context(2, 1);
    let sent = context
        .evaluate(
            r#"
const send = (d) => guestPort.postMessage(d);
send("one"); send("two");
clock = 0; send("back");
clock = 1000; send("again");
clock = 2000; send("later");
posted.filter((m) => m.t === "msg").map((m) => m.d).join(",")
"#,
        )
        .expect("messages");
    assert_eq!(sent.to_str().to_string(), "one,two,later");
}
