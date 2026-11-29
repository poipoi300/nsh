//! The guest boundary's pure parts: navigation classes, and the relay's
//! messages read from real JavaScriptCore values.

use nsh_core::guest::GuestGeneration;
use webkit6::javascriptcore;

use super::{Envelope, Malformed, Navigation, classify, read_envelope};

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
        Ok(Envelope::Port {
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
    match read("({t: 'msg', g: 2, d: 'x', f: false, a: true, c: 'window'})") {
        Ok(Envelope::Window {
            generation,
            text,
            focused: false,
            activated: true,
        }) => {
            assert_eq!(generation, GuestGeneration::from_raw(2));
            assert_eq!(text.read().as_deref(), Some("x"));
        }
        other => panic!("{other:?}"),
    }
    // Truthy non-booleans are not flags.
    assert!(matches!(
        read("({t: 'msg', g: 1, d: 'x', f: 1, a: 'yes', c: 'window'})"),
        Ok(Envelope::Window {
            focused: false,
            activated: false,
            ..
        })
    ));
    for bad in [
        "'a string'",
        "({t: 'doc', id: 'short'})",
        "({t: 'doc', id: 'ID'.toUpperCase()})",
        "({t: 'msg', g: 0, d: 'x', c: 'window'})",
        "({t: 'msg', g: 1.5, d: 'x', c: 'window'})",
        "({t: 'msg', g: '1', d: 'x', c: 'window'})",
        "({t: 'msg', g: 1, d: {}, c: 'window'})",
        // A port message names its document by id, a window one by
        // generation: never the other way, never both.
        "({t: 'msg', g: 1, d: 'x', c: 'port'})",
        "({t: 'msg', id: 'ID', d: 'x', c: 'window'})",
        "({t: 'msg', id: 'ID', g: 1, d: 'x', c: 'port'})",
        "({t: 'msg', g: 1, d: 'x', c: 'other'})",
        "({t: 'other', g: 1})",
        "({g: 1})",
    ] {
        assert_eq!(read(bad), Err(Malformed::Shape), "{bad}");
    }
}

#[test]
fn oversized_text_is_refused_from_its_length_before_it_is_copied() {
    let read = |script: &str| read_envelope(&value(script), 16);
    assert!(read("({t: 'msg', g: 1, d: 'x'.repeat(16), c: 'window'})").is_ok());
    assert_eq!(
        read("({t: 'msg', g: 1, d: 'x'.repeat(17), c: 'window'})"),
        Err(Malformed::TooLarge)
    );
    // Within the UTF-16 length but over in UTF-8 bytes: the host checks
    // the copy's bytes once the gate admitted it.
    match read("({t: 'msg', g: 1, d: '\u{e9}'.repeat(16), c: 'window'})") {
        Ok(Envelope::Window { text, .. }) => {
            assert_eq!(text.units, 16);
            assert_eq!(text.read().map(|t| t.len()), Some(32));
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn text_with_lone_surrogates_is_never_read_as_other_text() {
    let script = "({t: 'msg', g: 1, d: 'a\\uD800b', c: 'window'})";
    match read_envelope(&value(script), 16) {
        Ok(Envelope::Window { text, .. }) => {
            assert_eq!(text.units, 3);
            assert_eq!(text.read(), None);
        }
        other => panic!("{other:?}"),
    }
}
