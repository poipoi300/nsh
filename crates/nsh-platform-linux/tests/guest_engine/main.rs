//! Sandboxed guests in the real WebKitGTK engine (`harness = false`).
//!
//! Opens a window, so it runs only when `NSH_GUEST_ENGINE=1`: run it under
//! a headless compositor of your own with disposable storage (a private
//! `XDG_RUNTIME_DIR`, session bus and data directories), never in a desktop
//! session. Without the variable it prints that it skipped and passes.
//!
//! A Rust app shows two sibling guests (`/a` and `/s`) from a loopback
//! fixture server. The guests probe their own sandbox and report over their
//! document port; the app replies, asks guest A to navigate (its next
//! document is served slowly) and replies to the old document while the new
//! one loads. Optionally (`NSH_GUEST_CLICK=x,y`, sway's `SWAYSOCK`) it clicks
//! guest A's button with the compositor's pointer to check real activation,
//! and (`NSH_GUEST_SHOT=path`) saves a screenshot with `grim`.

use std::{
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

use nsh_core::prelude::*;
use nsh_platform_linux::{AppOptions, AppSource, Root, gtk4::glib, run_app};

/// What the app heard, one line per event.
static LOG: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// Requests the fixture server saw: path and `Cookie` header.
static REQUESTS: Mutex<Vec<(String, Option<String>)>> = Mutex::new(Vec::new());
static BASE: OnceLock<String> = OnceLock::new();
/// When the test started (the G guest's Loads are logged against it).
static START: OnceLock<Instant> = OnceLock::new();
/// Counts of the sibling guest's boundary (it floods), read at the end.
static COUNTS: Mutex<Option<nsh_core::guest::GuestCounts>> = Mutex::new(None);
/// The refs of the guests whose state is read at the end: the counted
/// guest (exact counts), the document-flood guest and the listener-less
/// guest.
static REFS: Mutex<Vec<RefState>> = Mutex::new(Vec::new());

/// A guest's name, current document and counts.
type RefState = (
    &'static str,
    Option<nsh_core::guest::GuestGeneration>,
    Option<nsh_core::guest::GuestCounts>,
);

fn log(line: String) {
    eprintln!("[guest] {line}");
    LOG.lock().unwrap().push(line);
}

const GUEST_A: &str = r#"<!doctype html><meta charset="utf-8"><title>guest A</title>
<body style="margin:0;background:#d8f3ee;font:16px sans-serif">
<button id="b" style="display:block;width:100%;height:140px;font-size:28px">guest A: click me</button>
<iframe id="n" src="/nested" style="width:300px;height:60px;border:1px solid #888"></iframe>
<script>
const report = {};
const probe = (name, f) => { try { report[name] = String(f()); } catch (e) { report[name] = "threw:" + e.name; } };
probe("scripts", () => "ran");
probe("origin", () => self.origin);
probe("parentDocument", () => parent.document.title);
probe("topDocument", () => top.document.title);
probe("webkit", () => typeof window.webkit);
probe("handlers", () => window.webkit && window.webkit.messageHandlers
  ? ["nsh", "nshGuest"].map(n => n + ":" + typeof window.webkit.messageHandlers[n]).join(",") : "none");
probe("nshBridge", () => typeof window.nsh);
probe("relay", () => typeof window.__nshGuest + "/" + typeof window.nshGuestRelay);
probe("cookie", () => { document.cookie = "guest=1"; return document.cookie; });
probe("localStorage", () => { localStorage.setItem("k", "v"); return localStorage.getItem("k"); });
probe("popup", () => window.open("/popup", "_blank"));
probe("topNavigation", () => { top.location.href = "/hijack"; return "no-throw"; });
document.body.click();
let port;
const nested = [];
addEventListener("message", (e) => {
  if (e.data === "nsh-guest-port" && e.ports[0] && !port) {
    port = e.ports[0];
    port.onmessage = (m) => onHost(m.data);
    report.size = innerWidth + "x" + innerHeight;
    port.postMessage({ kind: "report", report, nested });
    parent.postMessage(JSON.stringify({ kind: "window-hello" }), "*");
  } else if (e.source === document.getElementById("n").contentWindow) {
    nested.push(e.data);
    if (port) port.postMessage({ kind: "nested", data: e.data });
  }
});
document.getElementById("b").addEventListener("click", () => port && port.postMessage({ kind: "clicked" }));
function onHost(m) {
  if (m.kind === "ping") port.postMessage({ kind: "pong" });
  if (m.kind === "navigate") {
    port.postMessage({ kind: "about-to-navigate" });
    location.href = "/b?slow=1";
  }
  if (m.kind === "late") port.postMessage({ kind: "got-late" });
}
fetch("/cookie-probe", { credentials: "include" }).catch(() => {});
</script>"#;

const NESTED: &str = r#"<!doctype html><meta charset="utf-8"><body style="margin:0;background:#fde">nested
<script>
let parentDocument;
try { parentDocument = parent.document.title; } catch (e) { parentDocument = "threw:" + e.name; }
top.postMessage(JSON.stringify({ kind: "nested-to-top" }), "*");
parent.postMessage({ kind: "nested-up", origin: self.origin, parentDocument }, "*");
</script>"#;

const GUEST_B: &str = r#"<!doctype html><meta charset="utf-8"><title>guest B</title>
<body style="margin:0;height:100vh;background:#fff3c4;font:24px sans-serif">guest A, second document (click me)
<script>
const got = [];
let port;
document.addEventListener("click", () => port && port.postMessage({ kind: "clicked" }));
addEventListener("message", (e) => {
  if (e.data !== "nsh-guest-port" || !e.ports[0] || port) return;
  port = e.ports[0];
  port.onmessage = (m) => got.push(m.data);
  setTimeout(() => port.postMessage({ kind: "report-b", got, origin: self.origin }), 800);
});
</script>"#;

const SIBLING: &str = r#"<!doctype html><meta charset="utf-8"><title>sibling</title>
<body style="margin:0;background:#e3e0ff;font:20px sans-serif">sibling guest
<form action="/s-form" method="get"><input name="q" value="1"></form>
<script>
let port;
addEventListener("message", (e) => {
  if (e.data !== "nsh-guest-port" || !e.ports[0]) return;
  port = e.ports[0];
  let parentFrames;
  try { parentFrames = parent.frames.length + "/" + parent.document.title; } catch (err) { parentFrames = "threw:" + err.name; }
  port.postMessage({ kind: "sibling", page: location.pathname, parentFrames });
  if (location.pathname === "/s") {
    for (let i = 0; i < 100; i++) port.postMessage({ kind: "flood", i });
    port.postMessage({ kind: "big", pad: "x".repeat(300 * 1024) });
  }
  setInterval(() => port.postMessage({ kind: "sibling-tick", page: location.pathname }), 500);
  if (location.pathname === "/s") setTimeout(() => document.forms[0].submit(), 1500);
});
</script>"#;

/// DOM clobbering of the natives NSH's document script uses (MEDIUM-3); on
/// request it navigates to `about:blank` (LOW-1).
const CLOBBER: &str = r#"<!doctype html><meta charset="utf-8"><title>clobber</title>
<form name="hasFocus"></form><form name="userActivation"></form><img name="webkit">
<script>
addEventListener("message", (e) => {
  if (e.data !== "nsh-guest-port" || !e.ports[0]) return;
  const port = e.ports[0];
  port.onmessage = (m) => { if (m.data.kind === "blank") location.href = "about:blank"; };
  port.postMessage({ kind: "clobber-port", hasFocus: typeof document.hasFocus });
});
</script>"#;

/// New documents with no network at all (MEDIUM-1).
const DOCUMENT_FLOOD: &str = r#"<!doctype html><meta charset="utf-8"><title>flood</title>
<script>
setTimeout(() => {
  for (let n = 0; n < 25; n++) {
    document.open();
    document.write("<!doctype html><body>document " + n + "</body>");
    document.close();
  }
}, 300);
</script>"#;

/// Sends ten messages on its port and ten on its window (exact counts).
const COUNTED: &str = r#"<!doctype html><meta charset="utf-8"><title>counted</title>
<script>
addEventListener("message", (e) => {
  if (e.data !== "nsh-guest-port" || !e.ports[0]) return;
  for (let i = 0; i < 10; i++) e.ports[0].postMessage({ kind: "counted-port", i });
  for (let i = 0; i < 10; i++) parent.postMessage(JSON.stringify({ kind: "counted-window", i }), "*");
});
</script>"#;

/// R2-MEDIUM-1/2: a continuous document.open loop until 7 s, driven by a
/// MessageChannel (no network). It starts 300 ms after the guest loaded,
/// while the other guests still exchange their first messages (it keeps
/// the host's main thread busy: their counts stay exact all the same).
const CONTINUOUS_FLOOD: &str = r#"<!doctype html><meta charset="utf-8"><title>continuous</title>
<script>
const t0 = performance.now();
const ch = new MessageChannel();
let n = 0;
ch.port1.onmessage = () => {
  if (performance.now() - t0 > 7000) return;
  document.open();
  document.write("<p>" + n++ + "</p>");
  document.close();
  ch.port2.postMessage(0);
};
setTimeout(() => ch.port2.postMessage(0), 300);
</script>"#;

/// R2-LOW-2: a page that fires its own `load` while the real one hangs.
const SYNTHETIC_LOAD: &str = r#"<!doctype html><meta charset="utf-8"><title>synthetic</title>
<script>
addEventListener("message", (e) => {
  if (e.data === "nsh-guest-port" && e.ports[0]) e.ports[0].postMessage({ kind: "synthetic-got-port", readyState: document.readyState });
});
setTimeout(() => dispatchEvent(new Event("load")), 300);
</script><img src="/hang">"#;

/// R2-LOW-2: a page that stops `load` before the bubble phase.
const STOPPED_LOAD: &str = r#"<!doctype html><meta charset="utf-8"><title>stopped</title>
<script>
addEventListener("load", (e) => e.stopImmediatePropagation(), true);
addEventListener("message", (e) => {
  if (e.data === "nsh-guest-port" && e.ports[0]) e.ports[0].postMessage({ kind: "stopped-load-port" });
});
</script>"#;

/// A guest written for the web too: it says hello first.
const HELLO: &str = r#"<!doctype html><meta charset="utf-8"><title>hello</title>
<script>
addEventListener("message", (e) => {
  if (e.data !== "nsh-guest-port" || !e.ports[0]) return;
  e.ports[0].postMessage({ nshGuestHello: new URLSearchParams(location.hash.slice(1)).get("nsh-guest") });
  e.ports[0].postMessage({ kind: "after-hello" });
});
</script>"#;

/// R3-MEDIUM-1: documents 1 and 2 replace themselves as they load (`n`, or
/// 1); document 3 sends window messages as its port arrives, 500 ms and
/// 1.5 s later, and a port message at 500 ms. COAL's app takes 150 ms over
/// each Load (the next ones are coalesced); RL's guest paces Loads at a
/// burst of 2 and 1 a second.
const CHAIN: &str = r#"<!doctype html><meta charset="utf-8"><title>chain</title>
<script>
const name = location.pathname.slice(1);
const n = Number(new URLSearchParams(location.search).get("n")) || 1;
if (n < 3) addEventListener("load", () => location.replace("/" + name + "?n=" + (n + 1)));
else addEventListener("message", (e) => {
  if (e.data !== "nsh-guest-port" || !e.ports[0]) return;
  const port = e.ports[0];
  const say = (kind) => parent.postMessage(JSON.stringify({ kind }), "*");
  say(name + "3-window-0");
  setTimeout(() => { port.postMessage({ kind: name + "3-port-500" }); say(name + "3-window-500"); }, 500);
  setTimeout(() => say(name + "3-window-1500"), 1500);
});
</script>"#;

/// The loopback fixture server: guests, the nested document, and probes.
fn serve() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                if reader.read_line(&mut line).is_err() {
                    return;
                }
                let path = line.split_whitespace().nth(1).unwrap_or("/").to_owned();
                let mut cookie = None;
                loop {
                    let mut header = String::new();
                    if reader.read_line(&mut header).unwrap_or(0) == 0 || header == "\r\n" {
                        break;
                    }
                    if let Some(value) = header
                        .strip_prefix("Cookie:")
                        .or(header.strip_prefix("cookie:"))
                    {
                        cookie = Some(value.trim().to_owned());
                    }
                }
                REQUESTS.lock().unwrap().push((path.clone(), cookie));
                let route = path.split('?').next().unwrap_or("");
                let body = match route {
                    "/a" => GUEST_A,
                    "/nested" => NESTED,
                    "/b" => {
                        // Slow: the app replies to the old document meanwhile.
                        std::thread::sleep(Duration::from_millis(1500));
                        GUEST_B
                    }
                    "/s" | "/s-form" => SIBLING,
                    "/clobber" => CLOBBER,
                    "/document-flood" => DOCUMENT_FLOOD,
                    "/quiet" => "<!doctype html><title>quiet</title>quiet",
                    "/counted" => COUNTED,
                    "/continuous" => CONTINUOUS_FLOOD,
                    "/synthetic" => SYNTHETIC_LOAD,
                    "/stopped" => STOPPED_LOAD,
                    "/hello" => HELLO,
                    "/coal" | "/rl" => CHAIN,
                    // Never answers (the stream stays open until the test ends).
                    "/hang" => {
                        std::thread::sleep(Duration::from_secs(60));
                        ""
                    }
                    _ => "",
                };
                let status = if body.is_empty() {
                    "404 Not Found"
                } else {
                    "200 OK"
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nSet-Cookie: session=fixture; Path=/\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            });
        }
    });
    base
}

fn titled(title: &str) -> GuestOptions {
    let mut options = GuestOptions::default();
    options.title = title.into();
    options
}

/// `titled`, with a bucket of `burst` messages refilled at `per_second`.
fn paced(title: &str, burst: u32, per_second: u32, max_pending: usize) -> GuestOptions {
    let mut options = titled(title);
    options.ingress.burst = burst;
    options.ingress.per_second = per_second;
    options.ingress.max_pending = max_pending;
    options
}

#[component]
fn GuestApp() -> impl IntoElement {
    let base = BASE.get().unwrap().clone();
    let a = guest_ref();
    let s = guest_ref();
    let replied = signal(false);
    let a_events = a.clone();
    let on_a = move |event: &GuestEvent| {
        match event {
            GuestEvent::Load { generation } => {
                log(format!("A load {}", generation.get()));
                if generation.get() > 1 {
                    // The replaced document's generation, once the next one started.
                    let old = nsh_core::guest::GuestGeneration::from_raw(generation.get() - 1);
                    log(format!(
                        "A reply to the replaced g={}: {:?}",
                        old.get(),
                        a_events.post(old, r#"{"kind":"late"}"#)
                    ));
                }
            }
            GuestEvent::Message(m) => {
                let value: serde_json::Value = serde_json::from_str(&m.data).unwrap_or_default();
                let kind = value["kind"].as_str().unwrap_or("").to_owned();
                if kind != "flood" && kind != "sibling-tick" {
                    log(format!(
                        "A message g={} kind={kind} channel={:?} focused={} activated={:?} data={}",
                        m.generation.get(),
                        m.channel,
                        m.focused,
                        m.activated,
                        if m.data.len() > 900 {
                            &m.data[..900]
                        } else {
                            &m.data
                        }
                    ));
                } else if kind == "flood" {
                    log(format!("A flood {}", value["i"]));
                }
                let g = m.generation;
                match kind.as_str() {
                    "report" if !replied.get_untracked() => {
                        replied.set(true);
                        log(format!(
                            "A post ping: {:?}",
                            a_events.post(g, r#"{"kind":"ping"}"#)
                        ));
                    }
                    "pong" => {
                        log(format!(
                            "A post navigate: {:?}",
                            a_events.post(g, r#"{"kind":"navigate"}"#)
                        ));
                    }
                    "about-to-navigate" => {
                        let guest = a_events.clone();
                        set_timeout(Duration::from_millis(500), move || {
                            log(format!(
                                "A late reply to g={} while the next document loads: {:?} (current {:?})",
                                g.get(),
                                guest.post(g, r#"{"kind":"late"}"#),
                                guest.current().map(|c| c.get())
                            ));
                        });
                    }
                    _ => {}
                }
            }
            GuestEvent::Terminated { generation, reason } => {
                log(format!("A terminated {generation:?} {reason:?}"))
            }
            other => log(format!("A other {other:?}")),
        }
    };
    let s_events = s.clone();
    let on_s = move |event: &GuestEvent| match event {
        GuestEvent::Load { generation } => log(format!("S load {}", generation.get())),
        GuestEvent::Message(m) => {
            if let Some(counts) = s_events.counts() {
                *COUNTS.lock().unwrap() = Some(counts);
            }
            if m.data.contains(r#""kind":"flood""#) {
                log("S flood".into());
            } else {
                log(format!(
                    "S message g={} focused={} activated={:?} data={}",
                    m.generation.get(),
                    m.focused,
                    m.activated,
                    if m.data.len() > 900 {
                        &m.data[..900]
                    } else {
                        &m.data
                    }
                ));
            }
        }
        GuestEvent::Terminated { reason, .. } => log(format!("S terminated {reason:?}")),
        other => log(format!("S other {other:?}")),
    };
    spawn(async move {
        log(format!("available {}", sandboxed_guest_available().await));
    });
    // The clobbering guest, which navigates to about:blank when asked.
    let c = guest_ref();
    let c_events = c.clone();
    let on_c = move |event: &GuestEvent| match event {
        GuestEvent::Load { generation } => log(format!("C load {}", generation.get())),
        GuestEvent::Message(m) => {
            log(format!(
                "C message g={} data={}",
                m.generation.get(),
                m.data
            ));
            if m.data.contains("clobber-port") {
                log(format!(
                    "C post blank: {:?}",
                    c_events.post(m.generation, r#"{"kind":"blank"}"#)
                ));
            }
        }
        other => log(format!("C other {other:?}")),
    };
    // The document flood, the counted guest, and a guest with a ref but no
    // listener.
    let d = guest_ref();
    let on_d = move |event: &GuestEvent| {
        if let GuestEvent::Load { generation } = event {
            log(format!("D load {}", generation.get()));
        }
    };
    let f = guest_ref();
    let on_f = move |event: &GuestEvent| {
        if let GuestEvent::Message(m) = event {
            log(format!("F message channel={:?} data={}", m.channel, m.data));
        }
    };
    let e = guest_ref();
    let g = guest_ref();
    let on_g = move |event: &GuestEvent| {
        if let GuestEvent::Load { generation } = event {
            let at = START.get().unwrap().elapsed().as_millis();
            log(format!("G load {} at {at}", generation.get()));
        }
    };
    // R3-MEDIUM-1: the app is slow over COAL's Loads.
    let chain = |name: &'static str, slow: bool| {
        move |event: &GuestEvent| match event {
            GuestEvent::Load { generation } => {
                log(format!("{name} load {}", generation.get()));
                if slow {
                    std::thread::sleep(Duration::from_millis(150));
                }
            }
            GuestEvent::Message(m) => log(format!(
                "{name} message g={} channel={:?} data={}",
                m.generation.get(),
                m.channel,
                m.data
            )),
            _ => {}
        }
    };
    // The guests whose messages are only logged.
    let logged = |name: &'static str| {
        move |event: &GuestEvent| {
            if let GuestEvent::Message(m) = event {
                log(format!("{name} message data={}", m.data));
            }
        }
    };
    let (d_end, e_end, f_end, g_end) = (d.clone(), e.clone(), f.clone(), g.clone());
    set_timeout(Duration::from_millis(11_000), move || {
        let mut refs = REFS.lock().unwrap();
        for (name, guest) in [("D", &d_end), ("E", &e_end), ("F", &f_end), ("G", &g_end)] {
            refs.push((name, guest.current(), guest.counts()));
        }
        log(format!(
            "relay binds {}",
            nsh_platform_linux::guest_relay_binds()
        ));
    });
    view()
        .w_full()
        .h_full()
        .bg(rgb(0x202830))
        .child(
            sandboxed_guest(format!("{base}/a"), titled("Guest A"))
                .guest_ref(&a)
                .on_event(on_a)
                .w_full()
                .h(px(320.0)),
        )
        .child(view().h(px(16.0)))
        .child(
            sandboxed_guest(format!("{base}/s"), titled("Sibling"))
                .guest_ref(&s)
                .on_event(on_s)
                .w_full()
                .h(px(160.0)),
        )
        .child(
            view()
                .flex_row()
                .w_full()
                .h(px(60.0))
                .child(
                    sandboxed_guest(format!("{base}/clobber"), titled("Clobber"))
                        .guest_ref(&c)
                        .on_event(on_c)
                        .w(px(220.0))
                        .h_full(),
                )
                .child(
                    sandboxed_guest(format!("{base}/document-flood"), paced("Flood", 2, 1, 2))
                        .guest_ref(&d)
                        .on_event(on_d)
                        .w(px(220.0))
                        .h_full(),
                )
                .child(
                    sandboxed_guest(format!("{base}/quiet"), titled("No listener"))
                        .guest_ref(&e)
                        .w(px(220.0))
                        .h_full(),
                )
                .child(
                    sandboxed_guest(format!("{base}/counted"), paced("Counted", 3, 0, 16))
                        .guest_ref(&f)
                        .on_event(on_f)
                        .w(px(220.0))
                        .h_full(),
                ),
        )
        .child(
            view()
                .flex_row()
                .w_full()
                .h(px(40.0))
                .child(
                    sandboxed_guest(format!("{base}/continuous"), paced("Continuous", 2, 1, 2))
                        .guest_ref(&g)
                        .on_event(on_g)
                        .w(px(220.0))
                        .h_full(),
                )
                .child(
                    sandboxed_guest(format!("{base}/synthetic"), titled("Synthetic load"))
                        .on_event(logged("S2"))
                        .w(px(220.0))
                        .h_full(),
                )
                .child(
                    sandboxed_guest(format!("{base}/stopped"), titled("Stopped load"))
                        .on_event(logged("P"))
                        .w(px(220.0))
                        .h_full(),
                )
                .child(
                    sandboxed_guest(format!("{base}/hello"), titled("Hello"))
                        .on_event(logged("H"))
                        .w(px(220.0))
                        .h_full(),
                ),
        )
        .child(
            view()
                .flex_row()
                .w_full()
                .h(px(40.0))
                .child(
                    sandboxed_guest(format!("{base}/coal"), titled("Coalesced"))
                        .on_event(chain("COAL", true))
                        .w(px(220.0))
                        .h_full(),
                )
                .child(
                    sandboxed_guest(format!("{base}/rl"), paced("Paced loads", 2, 1, 16))
                        .on_event(chain("RL", false))
                        .w(px(220.0))
                        .h_full(),
                ),
        )
}

fn sway(args: &[&str]) {
    let status = std::process::Command::new("swaymsg").args(args).status();
    log(format!("swaymsg {args:?}: {status:?}"));
}

/// The checks, over what the app heard and the server saw.
fn verdict() -> Vec<(&'static str, bool, String)> {
    let log = LOG.lock().unwrap().clone();
    let requests = REQUESTS.lock().unwrap().clone();
    let find = |needle: &str| log.iter().find(|l| l.contains(needle)).cloned();
    let report = find("kind=report ").unwrap_or_default();
    let has = |needle: &str| report.contains(needle);
    let floods = log.iter().filter(|l| l.starts_with("S flood")).count();
    let counts = *COUNTS.lock().unwrap();
    let mut checks = vec![
        (
            "platform reports guests available",
            find("available true").is_some(),
            String::new(),
        ),
        (
            "guest A loaded as generation 1",
            find("A load 1").is_some(),
            String::new(),
        ),
        (
            "scripts run in the guest",
            has(r#"scripts":"ran"#),
            report.clone(),
        ),
        (
            // NSH's outer document has no style of its own (its CSP allows
            // none): the relay lays it out through the CSSOM.
            "the guest's frame fills its view (900 x 320)",
            has(r#"size":"900x320"#),
            String::new(),
        ),
        (
            "guest origin is opaque",
            has(r#"origin":"null"#),
            String::new(),
        ),
        (
            "guest cannot read the outer document",
            has(r#"parentDocument":"threw:SecurityError"#)
                && has(r#"topDocument":"threw:SecurityError"#),
            String::new(),
        ),
        (
            "guest sees no native message handler",
            has(r#"handlers":"none"#) || has(r#"handlers":"nsh:undefined,nshGuest:undefined"#),
            String::new(),
        ),
        (
            "guest has no window.nsh bridge or relay",
            has(r#"nshBridge":"undefined"#) && has(r#"relay":"undefined/undefined"#),
            String::new(),
        ),
        (
            "guest cookies are unavailable",
            !has(r#"cookie":"guest=1"#),
            String::new(),
        ),
        (
            "guest storage is unavailable",
            has(r#"localStorage":"threw:"#),
            String::new(),
        ),
        (
            "guest cannot open a popup",
            has(r#"popup":"null"#) || has(r#"popup":"threw:"#),
            String::new(),
        ),
        (
            "guest cannot navigate the host",
            has(r#"topNavigation":"threw:"#)
                && find("terminated").is_none()
                && !requests.iter().any(|(p, _)| p.starts_with("/hijack")),
            String::new(),
        ),
        (
            "no popup request reached the server",
            !requests.iter().any(|(p, _)| p.starts_with("/popup")),
            String::new(),
        ),
        (
            "no guest request carried a cookie",
            requests.iter().all(|(_, c)| c.is_none()),
            format!("{requests:?}"),
        ),
        (
            "report came on the port, synthetic click not activation",
            report.contains("channel=Port") && report.contains("activated=Some(false)"),
            String::new(),
        ),
        (
            "window channel accepted from the guest's window",
            find("kind=window-hello channel=Window").is_some(),
            String::new(),
        ),
        (
            "nested frame isolated from guest A",
            has(
                r#"nested":[{"kind":"nested-up","origin":"null","parentDocument":"threw:SecurityError"}]"#,
            ),
            String::new(),
        ),
        (
            "nested frame's message to the top never reached the app",
            find("nested-to-top").is_none(),
            String::new(),
        ),
        (
            "a flood was cut before the app",
            floods > 0 && floods < 100,
            format!("{floods} flood messages delivered, counts {counts:?}"),
        ),
        (
            "an oversized message never reached the app",
            !log.iter().any(|l| l.contains(r#""kind":"big""#)),
            String::new(),
        ),
        (
            "a reply reached the current document",
            find("kind=pong").is_some() && find("A post ping: Ok(())").is_some(),
            String::new(),
        ),
        (
            "a reply while the next document loads is sent, to the old one only",
            find("A late reply to g=1").is_some_and(|l| l.contains(": Ok(())"))
                && find("kind=got-late").is_some_and(|l| l.contains("g=1 ")),
            format!("{:?} / {:?}", find("A late reply"), find("kind=got-late")),
        ),
        (
            "a reply to the replaced document is refused once the next one started",
            find("A reply to the replaced g=1").is_some_and(|l| l.contains("Err(Stale)")),
            find("A reply to the replaced").unwrap_or_default(),
        ),
        (
            "the next document has generation 2",
            find("A load 2").is_some(),
            String::new(),
        ),
        (
            "the next document never got the late reply",
            find("kind=report-b").is_some_and(|l| l.contains(r#"got":[]"#) && l.contains("g=2"))
                && !log
                    .iter()
                    .any(|l| l.contains("kind=got-late") && !l.contains("g=1")),
            find("kind=report-b").unwrap_or_default(),
        ),
        (
            "sibling guest isolated and reported only to its own listener",
            find(r#"S message g=1"#).is_some_and(|l| l.contains("threw:SecurityError"))
                && !log
                    .iter()
                    .any(|l| l.starts_with("A ") && l.contains("sibling")),
            find("S message g=1").unwrap_or_default(),
        ),
        (
            "sibling form submission navigated it (generation 2)",
            find("S load 2").is_some()
                && requests.iter().any(|(p, _)| p.starts_with("/s-form?q=1")),
            String::new(),
        ),
    ];
    let refs = REFS.lock().unwrap().clone();
    let state = |name: &str| refs.iter().find(|(n, _, _)| *n == name).cloned();
    let d_loads: Vec<_> = log
        .iter()
        .filter(|l| l.starts_with("D load"))
        .cloned()
        .collect();
    let d_state = state("D");
    checks.extend([
        (
            "clobbered natives do not break the document port",
            find("C message g=1").is_some_and(|l| l.contains("clobber-port")),
            find("C message").unwrap_or_default(),
        ),
        (
            "a navigation to about:blank is a new document",
            find("C load 2").is_some(),
            log.iter()
                .filter(|l| l.starts_with("C "))
                .cloned()
                .collect::<Vec<_>>()
                .join(" | "),
        ),
        (
            "a document.open flood is paced, and its latest document reported",
            !d_loads.is_empty()
                && d_loads.len() <= 4
                && d_state.as_ref().and_then(|(_, g, _)| *g).is_some_and(|g| {
                    d_loads.last() == Some(&format!("D load {}", g.get())) && g.get() > 20
                }),
            format!("{d_loads:?}, current {d_state:?}"),
        ),
        (
            "a guest with a ref and no listener still tracks its document",
            state("E").and_then(|(_, g, _)| g).map(|g| g.get()) == Some(1),
            format!("{:?}", state("E")),
        ),
        (
            "the boundary's counts are exact (3 of 6 admitted, the rest rejected)",
            state("F").and_then(|(_, _, c)| c).is_some_and(|c| {
                (
                    c.admitted,
                    c.rejected,
                    c.delivered,
                    c.dropped,
                    c.posted,
                    c.loads,
                ) == (3, 3, 3, 0, 0, 1)
            }) && log.iter().filter(|l| l.starts_with("F message")).count() == 3,
            format!("{:?}", state("F")),
        ),
    ]);
    let g_loads: Vec<(u64, u128)> = log
        .iter()
        .filter_map(|l| {
            let rest = l.strip_prefix("G load ")?;
            let (g, at) = rest.split_once(" at ")?;
            Some((g.parse().ok()?, at.parse().ok()?))
        })
        .collect();
    let g_state = state("G").and_then(|(_, g, _)| g).map(|g| g.get());
    let binds: Option<u64> =
        find("relay binds ").and_then(|l| l["relay binds ".len()..].parse().ok());
    // The flood runs from about 300 ms after G's first document to 7 s.
    let flooding: Vec<_> = g_loads.iter().filter(|(g, _)| *g > 1).collect();
    let widest = flooding
        .windows(2)
        .map(|w| w[1].1 - w[0].1)
        .max()
        .unwrap_or(u128::MAX);
    checks.extend([
        (
            "a sub-millisecond document flood still reports a Load about each second",
            g_state.is_some_and(|g| g > 1000) && flooding.len() >= 4 && widest <= 1600,
            format!("current {g_state:?}, loads {g_loads:?}, widest gap {widest} ms"),
        ),
        (
            "a document flood asks the relay for nothing per document",
            g_state.is_some_and(|g| g > 1000) && binds.is_some_and(|b| b < 100),
            format!("relay binds {binds:?} for {g_state:?} documents"),
        ),
        (
            "a page's own load event gets it no port",
            find("S2 message").is_none() && requests.iter().any(|(p, _)| p == "/hang"),
            find("S2 message").unwrap_or_default(),
        ),
        (
            "a page that stops load in the capture phase still gets its port",
            find("P message").is_some_and(|l| l.contains("stopped-load-port")),
            String::new(),
        ),
        (
            "a hello is not the app's",
            find("H message").is_some_and(|l| l.contains("after-hello"))
                && !log.iter().any(|l| l.contains("nshGuestHello")),
            log.iter()
                .filter(|l| l.starts_with("H "))
                .cloned()
                .collect::<Vec<_>>()
                .join(" | "),
        ),
    ]);
    let chain = |name: &str, kinds: &[&str]| {
        let lines: Vec<_> = log
            .iter()
            .filter(|l| l.starts_with(&format!("{name} ")))
            .cloned()
            .collect();
        let ok = kinds.iter().all(|kind| {
            let channel = if kind.contains("-port-") {
                "Port"
            } else {
                "Window"
            };
            lines.iter().any(|l| {
                l.contains(&format!("g=3 channel={channel} "))
                    && l.contains(&format!(r#""kind":"{kind}""#))
            })
        });
        (ok, lines.join(" | "))
    };
    let (coal, coal_log) = chain(
        "COAL",
        &[
            "coal3-window-0",
            "coal3-port-500",
            "coal3-window-500",
            "coal3-window-1500",
        ],
    );
    // Burst 2 at 1/s: of the four, the first and the last are always due.
    let (rl, rl_log) = chain("RL", &["rl3-window-0", "rl3-window-1500"]);
    checks.extend([
        (
            "after a coalesced Load the window channel names the latest document",
            coal,
            coal_log,
        ),
        (
            "a paced Load drops no window message of its document",
            rl,
            rl_log,
        ),
    ]);
    if std::env::var_os("NSH_GUEST_CLICK").is_some() {
        let clicked = find("kind=clicked");
        checks.push((
            "a real click in guest A is focused activation",
            clicked
                .as_ref()
                .is_some_and(|l| l.contains("focused=true activated=Some(true)")),
            clicked.unwrap_or_default(),
        ));
        let ticks: Vec<_> = log
            .iter()
            .skip_while(|l| !l.contains("kind=clicked"))
            .filter(|l| l.starts_with("S message") && l.contains("sibling-tick"))
            .cloned()
            .collect();
        checks.push((
            "the click gave the sibling guest no activation",
            !ticks.is_empty() && ticks.iter().all(|l| l.contains("activated=Some(false)")),
            ticks.first().cloned().unwrap_or_default(),
        ));
    }
    checks
}

fn main() {
    if std::env::var_os("NSH_GUEST_ENGINE").is_none() {
        println!("guest_engine: skipped (set NSH_GUEST_ENGINE=1 under a headless compositor)");
        return;
    }
    BASE.set(serve()).unwrap();
    START.set(Instant::now()).unwrap();
    let started = Instant::now();
    glib::timeout_add_local(Duration::from_millis(250), {
        let mut clicked = false;
        let mut shot = false;
        move || {
            let t = started.elapsed();
            if !clicked && t > Duration::from_secs(6) {
                clicked = true;
                if let Ok(at) = std::env::var("NSH_GUEST_CLICK")
                    && std::env::var_os("NSH_GUEST_CLICK_EXTERNAL").is_none()
                {
                    let (x, y) = at.split_once(',').unwrap();
                    sway(&["seat", "-", "cursor", "set", x, y]);
                    sway(&["seat", "-", "cursor", "press", "button1"]);
                    sway(&["seat", "-", "cursor", "release", "button1"]);
                }
            }
            if !shot && t > Duration::from_secs(8) {
                shot = true;
                if let Ok(path) = std::env::var("NSH_GUEST_SHOT") {
                    let status = std::process::Command::new("grim").arg(&path).status();
                    log(format!("grim {path}: {status:?}"));
                }
            }
            if t > Duration::from_secs(12) {
                let checks = verdict();
                let failed = checks.iter().filter(|(_, ok, _)| !ok).count();
                for (name, ok, detail) in &checks {
                    println!(
                        "{} {name}{}",
                        if *ok { "PASS" } else { "FAIL" },
                        if *ok || detail.is_empty() {
                            String::new()
                        } else {
                            format!(": {detail}")
                        }
                    );
                }
                println!(
                    "guest_engine: {} passed, {failed} failed",
                    checks.len() - failed
                );
                std::process::exit(i32::from(failed > 0));
            }
            glib::ControlFlow::Continue
        }
    });
    let options = AppOptions {
        app_id: "dev.nsh.guest-engine-test".into(),
        title: "nsh guest engine test".into(),
        size: (900, 600),
        ..AppOptions::default()
    };
    run_app(AppSource::Rust(Root::new::<GuestApp>(|| ())), options);
}
