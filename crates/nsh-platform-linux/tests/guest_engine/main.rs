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
/// Counts of the sibling guest's boundary (it floods), read at the end.
static COUNTS: Mutex<Option<nsh_core::guest::GuestCounts>> = Mutex::new(None);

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
                        "A message g={} kind={kind} channel={:?} focused={} activated={} data={}",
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
                    "S message g={} focused={} activated={} data={}",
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
                .h(px(200.0)),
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
            report.contains("channel=Port") && report.contains("activated=false"),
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
            "a reply while the next document loads goes only to the old one",
            find("A late reply to g=1").is_some(),
            find("A late reply").unwrap_or_default(),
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
    if std::env::var_os("NSH_GUEST_CLICK").is_some() {
        let clicked = find("kind=clicked");
        checks.push((
            "a real click in guest A is focused activation",
            clicked
                .as_ref()
                .is_some_and(|l| l.contains("focused=true activated=true")),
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
            !ticks.is_empty() && ticks.iter().all(|l| l.contains("activated=false")),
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
