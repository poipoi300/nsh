//! `PluginSpec::handle_paste_event`: a plugin sees each paste's plain text
//! and HTML together, before the view parses either; consumed, it inserts
//! what the plugin dispatches (one undoable step), declined, the view's
//! own paste runs as before. Consecutive pastes never share a flavor.

use std::sync::{Arc, Mutex};

use nsh_base::rich_editor::{
    model::{ResolvedPos, Slice},
    state::{EditorState, PluginSpec, Transaction, TransactionOrigin},
    view::{PASTE_HTML_LIMIT, RichEditorPastedFiles},
};
use nsh_core::{EventKind, EventPayload, PasteDropped, PastedFile};

use super::*;

/// What the recorder saw of each paste, and the origins of the
/// transactions applied.
#[derive(Default)]
struct Seen {
    pastes: Vec<(String, String)>,
    text_transforms: Vec<bool>,
    text_parses: Vec<bool>,
    slice_transforms: usize,
    dropped: Vec<PasteDropped>,
    origins: Vec<Option<TransactionOrigin>>,
}

/// Records every paste event; consuming, it replaces the selection with
/// `«text»` (escaped as Rust's `escape_debug`), plus `+chip` when the HTML
/// carries a fragment attribute (as an app importing records from it
/// would), in one transaction.
struct Recorder {
    seen: Arc<Mutex<Seen>>,
    consume: bool,
}

impl PluginSpec for Recorder {
    fn transform_pasted(&self, _state: &EditorState, slice: Slice) -> Slice {
        self.seen.lock().unwrap().slice_transforms += 1;
        slice
    }

    fn transform_pasted_text(&self, _state: &EditorState, text: String, plain: bool) -> String {
        self.seen.lock().unwrap().text_transforms.push(plain);
        text
    }

    fn clipboard_text_parser(
        &self,
        _state: &EditorState,
        _text: &str,
        _context: &ResolvedPos,
        plain: bool,
    ) -> Option<Slice> {
        self.seen.lock().unwrap().text_parses.push(plain);
        None
    }

    fn handle_paste_event(
        &self,
        state: &EditorState,
        event: &PasteEvent,
        dispatch: &mut dyn FnMut(Transaction),
    ) -> bool {
        self.seen
            .lock()
            .unwrap()
            .pastes
            .push((event.text.clone(), event.html.clone()));
        self.seen.lock().unwrap().dropped.push(event.dropped);
        if !self.consume {
            return false;
        }
        let chip = if event.html.contains("data-t3-context-fragment=") {
            "+chip"
        } else {
            ""
        };
        let mut tr = state.tr();
        tr.insert_text(
            &format!("«{}»{chip}", event.text.escape_debug()),
            None,
            None,
        );
        dispatch(tr);
        true
    }

    fn filter_transaction(&self, tr: &Transaction, _state: &EditorState) -> bool {
        self.seen.lock().unwrap().origins.push(tr.origin().cloned());
        true
    }
}

fn recorded_session(doc: Value, consume: bool) -> (EditorSession, Arc<Mutex<Seen>>) {
    let seen = Arc::new(Mutex::new(Seen::default()));
    let schema = schema();
    let mut plugins: Vec<nsh_base::rich_editor::state::Plugin> = vec![Arc::new(Recorder {
        seen: seen.clone(),
        consume,
    })];
    plugins.extend(markdown(Default::default()));
    plugins.extend(starter::plugins(&schema));
    let doc = schema.node_from_json(&doc).unwrap();
    let state =
        EditorState::create(EditorStateConfig::new(schema).doc(doc).plugins(plugins)).unwrap();
    (EditorSession::new(state, NodeViews::new()), seen)
}

/// The shared harness (`Harness`) over a recorded session, with a file
/// handler counting `onPasteFiles` and an accessibility label on the sink
/// (`label:Pasted into`), so a test can address its input directly.
#[component]
fn PasteHarness(props: PasteHarnessProps) -> impl IntoElement {
    let session = props.session.clone().expect("a session");
    let read = {
        let session = session.clone();
        move || {
            let state = session.state();
            let doc = state.doc().clone();
            (doc_text(&doc), doc.to_string())
        }
    };
    let shown = signal(read());
    let files = signal((0usize, false));
    let editable = props.editable;
    view()
        .child(
            view().test_id("editor").w(px(600.0)).h(px(400.0)).child(
                rich_editor()
                    .editor(session)
                    .editable(editable)
                    .accessibility_label("Pasted into")
                    .size_full()
                    .on_change(move |_: &_| shown.set(read()))
                    .on_paste_files(move |f: &RichEditorPastedFiles| {
                        files.set((files.get_untracked().0 + 1, f.dropped))
                    }),
            ),
        )
        .child(text(move || format!("Doc {:?}", shown.get().0)))
        .child(text(move || format!("Tree {}", shown.get().1)))
        .child(text(move || {
            let (count, dropped) = files.get();
            format!(
                "Files {count}{}",
                if dropped { " some dropped" } else { "" }
            )
        }))
        .child(text("Ready"))
}

#[derive(Clone, PartialEq, Props)]
struct PasteHarnessProps {
    session: Option<EditorSession>,
    editable: bool,
}

fn start_recorded(doc: Value, consume: bool, editable: bool) -> (Headless, Arc<Mutex<Seen>>) {
    let (session, seen) = recorded_session(doc, consume);
    let config = EngineConfig {
        viewport: Size::new(px(800.0), px(900.0)),
        ..EngineConfig::new(Root::new::<PasteHarness>(move || PasteHarnessProps {
            session: Some(session.clone()),
            editable,
        }))
    };
    let mut app = Headless::start(config).expect("the engine starts");
    app.wait_for("text:Ready").unwrap();
    (app, seen)
}

fn paste_of(text: &str, html: &str) -> PasteEvent {
    let mut paste = PasteEvent::default();
    paste.text = text.into();
    paste.html = html.into();
    paste
}

fn pastes(seen: &Arc<Mutex<Seen>>) -> Vec<(String, String)> {
    seen.lock().unwrap().pastes.clone()
}

const FRAGMENT_HTML: &str = "<meta charset=\"utf-8\"><div data-t3-context-fragment=\"%7B%22v%22%3A1%7D\"><p>see <b>@chip</b></p></div>";

#[test]
fn a_paste_reaches_the_hook_with_both_flavors_byte_for_byte() {
    let (mut app, seen) = start_recorded(paragraphs(&[""]), true, true);
    // Distinct flavors, non-ASCII, CRLF and a NUL kept as the platform gave
    // them: the hook runs before either is parsed or normalized.
    let text = "see @chip\r\nnext é\u{0}";
    app.paste("id:editor", &paste_of(text, FRAGMENT_HTML))
        .unwrap();
    see(&mut app, &doc(&format!("«{}»+chip", text.escape_debug())));
    assert_eq!(pastes(&seen), [(text.to_owned(), FRAGMENT_HTML.to_owned())]);
    // One transaction, origin `Paste` (the hook set none); one undo takes
    // it back whole.
    let origins = seen.lock().unwrap().origins.clone();
    assert_eq!(origins, [Some(TransactionOrigin::Paste)]);
    keys(&mut app, &["mod+z"]);
    see(&mut app, &doc(""));
}

#[test]
fn consecutive_pastes_in_one_engine_turn_never_share_a_flavor() {
    let (mut app, seen) = start_recorded(paragraphs(&[""]), true, true);
    app.paste("id:editor", &paste_of("", "")).unwrap();
    let sink = app.screen().id("label:Pasted into").unwrap();
    // An HTML-only paste, then a text-only one, sent without the test
    // yielding between them: the engine takes both in one turn, before any
    // task or effect runs.
    let control = app.engine().control();
    control.dispatch_event(
        sink,
        EventKind::Paste,
        EventPayload::Paste(Box::new(paste_of("", FRAGMENT_HTML))),
    );
    control.dispatch_event(
        sink,
        EventKind::Paste,
        EventPayload::Paste(Box::new(paste_of("plain", ""))),
    );
    // The second paste's insertion carries no chip: the first paste's
    // fragment did not carry over.
    see(&mut app, &doc("«»+chip«plain»"));
    assert_eq!(
        pastes(&seen),
        [
            (String::new(), FRAGMENT_HTML.to_owned()),
            ("plain".to_owned(), String::new()),
        ]
    );
}

#[test]
fn plain_text_into_a_code_block_reaches_the_hook_too() {
    let (mut app, seen) = start_recorded(
        json!({"type": "doc", "content": [{"type": "codeBlock"}]}),
        true,
        true,
    );
    app.paste("id:editor", &paste_of("# T\n- a", "<p>x</p>"))
        .unwrap();
    // The code block, then the paragraph after it (`|`).
    see(&mut app, &doc("«# T\\n- a»|"));
    assert_eq!(
        pastes(&seen),
        [("# T\n- a".to_owned(), "<p>x</p>".to_owned())]
    );
}

#[test]
fn a_declined_paste_keeps_the_views_html_and_plain_text_pastes() {
    let (mut app, seen) = start_recorded(paragraphs(&[""]), false, true);
    app.paste(
        "id:editor",
        &paste_of("some bold", "<p>some <strong>bold</strong></p>"),
    )
    .unwrap();
    see(&mut app, r#"Tree doc(paragraph("some ", bold("bold")))"#);
    // Plain text (no HTML), as before.
    app.paste("id:editor", &paste_of("plain", "")).unwrap();
    see(&mut app, &doc("some boldplain"));
    // HTML that parses to nothing falls back to the text.
    app.paste("id:editor", &paste_of("x", "<meta charset=\"utf-8\">"))
        .unwrap();
    see(&mut app, &doc("some boldplainx"));
    assert_eq!(pastes(&seen).len(), 3);
    let origins = seen.lock().unwrap().origins.clone();
    assert!(origins.iter().all(|o| o == &Some(TransactionOrigin::Paste)));
}

#[test]
fn an_explicit_plain_paste_preserves_markdown_syntax_and_sets_the_text_hooks_flag() {
    let (mut app, seen) = start_recorded(paragraphs(&[""]), false, true);
    let mut event = PasteEvent::plain_text("# Heading\n\n- **bold**");
    event.html = "<p><em>html</em></p>".into();
    app.paste("id:editor", &event).unwrap();
    see(
        &mut app,
        r##"Tree doc(paragraph("# Heading"), paragraph, paragraph("- **bold**"))"##,
    );
    let seen = seen.lock().unwrap();
    assert_eq!(seen.text_transforms, [true]);
    assert_eq!(seen.text_parses, [true]);
    assert_eq!(seen.slice_transforms, 1);
}

#[test]
fn a_read_only_editor_asks_no_hook() {
    let (mut app, seen) = start_recorded(paragraphs(&["x"]), true, false);
    let sink = app.screen().id("label:Pasted into").unwrap();
    app.engine().control().dispatch_event(
        sink,
        EventKind::Paste,
        EventPayload::Paste(Box::new(paste_of("a", "<b>a</b>"))),
    );
    app.wait(Duration::from_millis(100)).unwrap();
    see(&mut app, &doc("x"));
    assert!(pastes(&seen).is_empty());
}

#[test]
fn a_paste_with_files_goes_to_the_file_handler_once_and_not_the_hook() {
    let (mut app, seen) = start_recorded(paragraphs(&[""]), true, true);
    let mut paste = paste_of("shot.png", "<img src=\"x\">");
    paste
        .files
        .push(PastedFile::new("shot.png", "image/png", vec![1, 2, 3]));
    app.paste("id:editor", &paste).unwrap();
    see(&mut app, "Files 1");
    see(&mut app, &doc(""));
    assert!(pastes(&seen).is_empty());
}

#[test]
fn an_empty_paste_asks_no_hook() {
    let (mut app, seen) = start_recorded(paragraphs(&[""]), true, true);
    app.paste("id:editor", &paste_of("", "")).unwrap();
    app.wait(Duration::from_millis(100)).unwrap();
    assert!(pastes(&seen).is_empty());
}

#[test]
fn html_over_the_limit_is_dropped_and_the_text_kept() {
    let (mut app, seen) = start_recorded(paragraphs(&[""]), true, true);
    let html = "x".repeat(PASTE_HTML_LIMIT + 1);
    app.paste("id:editor", &paste_of("kept", &html)).unwrap();
    see(&mut app, &doc("«kept»"));
    assert_eq!(pastes(&seen), [("kept".to_owned(), String::new())]);
    // The plugin hears the HTML was left out.
    let dropped = seen.lock().unwrap().dropped.clone();
    assert!(dropped[0].html && !dropped[0].text);
}

/// A paste the platform left everything out of (text past its limit, so
/// `text` is empty) still reaches the plugins, which tell the user; an
/// app hears files left out with the files it got.
#[test]
fn a_paste_left_out_past_a_limit_still_reaches_the_hook() {
    let (mut app, seen) = start_recorded(paragraphs(&[""]), true, true);
    let mut paste = paste_of("", "");
    paste.dropped.text = true;
    app.paste("id:editor", &paste).unwrap();
    see(&mut app, &doc("«»"));
    assert_eq!(pastes(&seen), [(String::new(), String::new())]);
    assert!(seen.lock().unwrap().dropped[0].text);

    let mut paste = paste_of("", "");
    paste
        .files
        .push(PastedFile::new("a.png", "image/png", vec![1]));
    paste.dropped.files = 3;
    app.paste("id:editor", &paste).unwrap();
    see(&mut app, "Files 1 some dropped");
    assert_eq!(pastes(&seen).len(), 1);
}

/// A paste whose files or `file:` URLs were all left out past their limits
/// (one image over 80 MiB, a file manager's URLs too long) is still a file
/// paste (review round 3): `onPasteFiles` hears `dropped`, and nothing the
/// clipboard holds beside them (a browser's `<img>`, a file manager's path
/// text) goes into the document, whether a plugin would take it or not.
#[test]
fn a_paste_whose_files_were_all_left_out_inserts_nothing() {
    for consume in [false, true] {
        let (mut app, seen) = start_recorded(paragraphs(&[""]), consume, true);
        let mut image = paste_of("shot.png", "<img src=\"x\">");
        image.dropped.files = 1;
        app.paste("id:editor", &image).unwrap();
        see(&mut app, "Files 1 some dropped");
        let mut paths = paste_of("/tmp/huge_name", "");
        paths.dropped.uris = 1;
        app.paste("id:editor", &paths).unwrap();
        see(&mut app, "Files 2 some dropped");
        app.wait(Duration::from_millis(100)).unwrap();
        see(&mut app, r#"Tree doc(paragraph)"#);
        assert!(pastes(&seen).is_empty(), "consume {consume}");
    }
}
