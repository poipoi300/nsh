//! The app's keyboard shortcuts (`nsh/keymap`): the table the engine
//! mounts ([`MountItem::Keymap`](nsh_core::MountItem::Keymap)) becomes a
//! global-scope `gtk::ShortcutController` on the root view of each of the
//! app's windows (the main one and its own), one shortcut per binding,
//! newest first (GTK tries a controller's shortcuts in order).
//!
//! GTK matches the triggers, also on the keys of the layout's Latin group
//! under other layouts, as it does the application's accelerators. A
//! binding's action decides on the spot whether it fires (where the focus
//! is: `KeyBinding::in_text`; Return and Space on a focused control only
//! when `KeyBinding::for_focus`), reports it to JS with the root's
//! `KeyCommand` event and stops the key; JS runs the handler afterwards.
//! A binding that does not fire, or fires and passes the key through
//! (`KeyBinding::pass_through`), lets GTK try the next shortcut and then
//! the focus widget.
//!
//! A view that hears the raw keys ([`crate::keyboard`]) runs the bindings
//! itself, once, before it is notified ([`raw`]): the newest eligible
//! binding reports its `KeyCommand` there, as the controller would choose
//! it (an exact match before a Latin-group layout fallback), and its
//! shortcut's action does not report the same press again. Other views
//! keep the controller's path unchanged.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::Arc,
};

use gtk4::{self as gtk, glib, prelude::*};
use nsh_core::{
    EventKind, EventPayload, NodeId, ROOT_ID,
    keymap::{Key, KeyBinding, Keymap, Keystroke},
    platform::Os,
};

use crate::{surface::Surface, view::NshView};

/// A surface's shortcut controllers, while it has bindings.
#[derive(Default)]
pub(crate) struct KeymapState {
    /// The bindings.
    keymap: RefCell<Option<Arc<Keymap>>>,
    /// A controller on each window's root view.
    controllers: RefCell<Vec<(glib::WeakRef<NshView>, gtk::ShortcutController)>>,
    /// Each binding's trigger and the binding, for [`claims`] (a binding
    /// passing its key through claims none) and for the shortcut dispatch a
    /// raw view runs itself ([`raw`]).
    triggers: RefCell<Vec<Claim>>,
    /// The binding whose key is held down (GDK does not mark auto-repeats):
    /// it does not fire again until a key is released.
    held: Rc<Cell<Option<u32>>>,
    /// The windows' key controllers that see releases, and their windows.
    releases: RefCell<Vec<(glib::WeakRef<gtk::Window>, gtk::EventControllerKey)>>,
    /// A raw view's dispatch ran the app's bindings for the press in
    /// flight ([`raw`]): no shortcut reports or consumes it again, whichever
    /// binding the controller reaches.
    raw_fired: Cell<bool>,
    /// The hardware code from the window's capture controller for the
    /// press the global shortcut controller is about to handle.
    press_code: Cell<&'static str>,
}

/// A binding's trigger and when a press of it is the binding's, for
/// [`claims`].
struct Claim {
    trigger: gtk::ShortcutTrigger,
    /// The binding: a raw view's dispatch reports it ([`raw`]).
    binding: KeyBinding,
    /// It fires in a text field (`KeyBinding::in_text`).
    in_text: bool,
    /// Its window (`KeyBinding::window`).
    window: Option<NodeId>,
    /// It gives way to a focused control ([`gives_way`]).
    yields: bool,
}

/// `MountItem::Keymap`: replaces the surface's shortcuts.
pub(crate) fn set(surface: &Rc<Surface>, keymap: Arc<Keymap>) {
    clear(surface);
    if keymap.is_empty() {
        return;
    }
    // What a press of the menus' shortcuts gives way to (`claims`) and how
    // a raw view's own dispatch runs them ([`raw`]).
    let display = surface.root.display();
    let mut triggers = Vec::new();
    for binding in keymap.bindings().iter().rev() {
        if skipped(binding) {
            continue;
        }
        if let Some(trigger) = trigger(&binding.keystroke, |key| shifted(&display, key))
            .and_then(|t| gtk::ShortcutTrigger::parse_string(&t))
        {
            triggers.push(Claim {
                trigger,
                binding: *binding,
                in_text: binding.in_text,
                window: binding.window,
                yields: gives_way(binding),
            });
        }
    }
    *surface.keymap.triggers.borrow_mut() = triggers;
    *surface.keymap.keymap.borrow_mut() = Some(keymap);
    attach(surface, &surface.root);
    for (_, root) in crate::window::roots(surface) {
        attach(surface, &root);
    }
}

/// The dev host's Ctrl+R reloads, whatever the app binds.
fn skipped(binding: &nsh_core::keymap::KeyBinding) -> bool {
    cfg!(feature = "dev") && binding.keystroke.reloads(Os::Linux)
}

/// Gives the root view of a window (`root`) the app's shortcuts: a window
/// of the app's own as it opens, every window as the bindings change.
pub(crate) fn attach(surface: &Rc<Surface>, root: &NshView) {
    let keymap = surface.keymap.keymap.borrow().clone();
    let Some(keymap) = keymap else {
        return;
    };
    let mut controllers = surface.keymap.controllers.borrow_mut();
    controllers.retain(|(r, _)| r.upgrade().is_some());
    if controllers
        .iter()
        .any(|(r, _)| r.upgrade().as_ref() == Some(root))
    {
        return;
    }
    let controller = gtk::ShortcutController::new();
    controller.set_scope(gtk::ShortcutScope::Global);
    // The window runs global controllers in their phase: in the bubble
    // phase the focused field (and its own capture controller) would see
    // the key first, and `when: "always"` could not take Ctrl+A from it.
    controller.set_propagation_phase(gtk::PropagationPhase::Capture);
    let display = root.display();
    // Only the window's own bindings (and JS's, of no window).
    let window = root.id();
    for binding in keymap.bindings().iter().rev() {
        if skipped(binding) || binding.window.is_some_and(|w| w != window) {
            continue;
        }
        let Some(trigger) = trigger(&binding.keystroke, |key| shifted(&display, key)) else {
            continue;
        };
        let weak = Rc::downgrade(surface);
        let (id, in_text, repeat) = (binding.id, binding.in_text, binding.repeat);
        let yields = gives_way(binding);
        let pass_through = binding.pass_through;
        // The widget is the root view of the window the key is in.
        let action = gtk::CallbackAction::new(move |widget, _| match weak.upgrade() {
            Some(surface) if fires(&surface, widget, in_text, yields) => {
                if let Some(window) = widget.root().and_downcast::<gtk::Window>() {
                    watch_releases(&surface, &window);
                }
                if !controller_acts(&surface.keymap) {
                    // The raw view's own lookup ran the newest eligible
                    // binding already: no shortcut reports (or consumes)
                    // this press again.
                    return glib::Propagation::Proceed;
                }
                let held = &surface.keymap.held;
                if repeat || held.get() != Some(id) {
                    held.set(Some(id));
                    surface.event(
                        ROOT_ID,
                        EventKind::KeyCommand,
                        EventPayload::key_command(id, surface.keymap.press_code.get()),
                    );
                }
                if pass_through {
                    glib::Propagation::Proceed
                } else {
                    glib::Propagation::Stop
                }
            }
            _ => glib::Propagation::Proceed,
        });
        let Some(trigger) = gtk::ShortcutTrigger::parse_string(&trigger) else {
            continue;
        };
        controller.add_shortcut(gtk::Shortcut::new(Some(trigger), Some(action)));
    }
    root.add_controller(controller.clone());
    controllers.push((root.downgrade(), controller));
}

/// Removes the surface's shortcuts (the app stopped).
pub(crate) fn clear(surface: &Surface) {
    for (root, controller) in surface.keymap.controllers.borrow_mut().drain(..) {
        if let Some(root) = root.upgrade() {
            root.remove_controller(&controller);
        }
    }
    for (window, keys) in surface.keymap.releases.borrow_mut().drain(..) {
        if let Some(window) = window.upgrade() {
            window.remove_controller(&keys);
        }
    }
    surface.keymap.held.set(None);
    surface.keymap.raw_fired.set(false);
    surface.keymap.press_code.set("");
    surface.keymap.triggers.borrow_mut().clear();
    surface.keymap.keymap.borrow_mut().take();
}

/// A key pressed without a GDK event (GTK takes no made-up ones; `nsh test
/// --target linux`): the newest binding of `stroke` that fires where the
/// focus is reports it, as its shortcut's action would. Whether it took
/// the key: false if none fired or the one that did passes it through.
#[cfg(feature = "dev")]
pub(crate) fn press(surface: &Surface, stroke: Keystroke) -> bool {
    let keymap = surface.keymap.keymap.borrow().clone();
    let Some(keymap) = keymap else {
        return false;
    };
    let root = crate::window::key_root(surface);
    let fired = keymap.bindings().iter().rev().find(|b| {
        b.keystroke == stroke
            && b.window.is_none_or(|w| w == root.id())
            && fires(surface, root.upcast_ref(), b.in_text, gives_way(b))
    });
    if let Some(binding) = fired {
        surface.event(
            ROOT_ID,
            EventKind::KeyCommand,
            EventPayload::key_command(binding.id, ""),
        );
    }
    fired.is_some_and(|b| !b.pass_through)
}

/// Whether a binding fires for `event` where the focus is: the application
/// menu's shortcuts (`chrome.rs`), whose controller the window runs first,
/// give way to it, as menus' key equivalents do on macOS. Any match counts,
/// a Latin-group partial fallback too: this asks whether the app's own
/// dispatch takes the key, and [`raw`] or the shortcut controller then
/// chooses the best matching binding.
pub(crate) fn claims(surface: &Surface, event: &gtk::gdk::Event) -> bool {
    // The root view of the window the key is in.
    let root = event
        .surface()
        .and_then(|s| crate::window::root_at(surface, &s))
        .unwrap_or_else(|| surface.root.clone());
    surface.keymap.triggers.borrow().iter().any(|claim| {
        !claim.binding.pass_through
            && claim.trigger.trigger(event, false) != gtk::gdk::KeyMatch::None
            && claim.window.is_none_or(|w| w == root.id())
            && fires(surface, root.upcast_ref(), claim.in_text, claim.yields)
    })
}

/// A focused text control's Rust binding when GTK cannot match its typed
/// key. The binding must opt in to matching a non-Latin letter by position.
pub(crate) fn physical_focus_fallback(
    surface: &Surface,
    window: &gtk::Window,
    event: &gtk::gdk::Event,
    keyval: gtk::gdk::Key,
    keycode: u32,
    state: gtk::gdk::ModifierType,
) -> bool {
    let code = surface.keymap.press_code.get();
    let Some(stroke) = physical_letter(keyval, code, state) else {
        return false;
    };
    let root = event
        .surface()
        .and_then(|s| crate::window::root_at(surface, &s))
        .unwrap_or_else(|| surface.root.clone());
    let binding = {
        let triggers = surface.keymap.triggers.borrow();
        let eligible = |claim: &&Claim| {
            claim.window.is_none_or(|w| w == root.id())
                && fires(surface, root.upcast_ref(), claim.in_text, claim.yields)
        };
        let Some(claim) = triggers.iter().filter(eligible).find(|claim| {
            claim.binding.for_focus
                && claim.binding.physical_letter_fallback
                && claim.window == Some(root.id())
                && claim.binding.keystroke == stroke
        }) else {
            return false;
        };
        // Give GTK the same priority it has on a Latin layout, including
        // eligible bindings that let a matching key pass through.
        if triggers
            .iter()
            .filter(eligible)
            .any(|claim| claim.trigger.trigger(event, false) != gtk::gdk::KeyMatch::None)
        {
            return false;
        }
        claim.binding
    };
    let repeat = crate::keyboard::held(surface, window, keycode);
    if !repeat || binding.repeat {
        surface.event(
            ROOT_ID,
            EventKind::KeyCommand,
            EventPayload::key_command(binding.id, code),
        );
    }
    !binding.pass_through
}

pub(crate) fn physical_letter(
    keyval: gtk::gdk::Key,
    code: &str,
    state: gtk::gdk::ModifierType,
) -> Option<Keystroke> {
    use glib::{Unichar, UnicodeScript, UnicodeType};

    let modifiers = crate::input::modifiers(state);
    if !modifiers.ctrl || modifiers.alt || modifiers.cmd || alt_graph(state) {
        return None;
    }
    let key = keyval.to_unicode()?;
    // Match the pressed character's Unicode script, including on mixed-group layouts.
    if !matches!(
        key.unicode_type(),
        UnicodeType::LowercaseLetter
            | UnicodeType::ModifierLetter
            | UnicodeType::OtherLetter
            | UnicodeType::TitlecaseLetter
            | UnicodeType::UppercaseLetter
    ) || matches!(
        key.script(),
        UnicodeScript::Latin
            | UnicodeScript::Common
            | UnicodeScript::Inherited
            | UnicodeScript::Unknown
    ) {
        return None;
    }
    let [letter] = code.strip_prefix("Key")?.as_bytes() else {
        return None;
    };
    Some(Keystroke {
        key: Key::Char(letter.to_ascii_lowercase().into()),
        modifiers,
    })
}

/// XKB's level-three modifier. GDK keeps it in its private modifier bits.
pub(crate) fn alt_graph(state: gtk::gdk::ModifierType) -> bool {
    const MOD5_MASK: u32 = 1 << 7;
    state.bits() & MOD5_MASK != 0
}

/// Listens to the releases of `window` (once per window), so that a held
/// key's binding fires again after it is released.
fn watch_releases(surface: &Surface, window: &gtk::Window) {
    let mut releases = surface.keymap.releases.borrow_mut();
    releases.retain(|(w, _)| w.upgrade().is_some());
    if releases
        .iter()
        .any(|(w, _)| w.upgrade().as_ref() == Some(window))
    {
        return;
    }
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    let held = surface.keymap.held.clone();
    keys.connect_key_released(move |_, _, _, _| held.set(None));
    window.add_controller(keys.clone());
    releases.push((window.downgrade(), keys));
}

/// What the app's bindings did with a key a raw view hears.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RawFire {
    /// No binding takes it: the raw view, its capture rule and the
    /// platform's defaults.
    None,
    /// A binding reported it and took it: nothing hears the key after.
    Consumed,
    /// A binding reported it and passes the key on: the raw view and the
    /// defaults still get it.
    Passed,
}

/// Records the physical key before the window's global shortcut controller
/// can fire, and clears the raw-dispatch decision for the preceding press.
pub(crate) fn begin_press(surface: &Surface, event: Option<&gtk::gdk::Event>) {
    surface.keymap.raw_fired.set(false);
    surface.keymap.press_code.set(physical_code(event));
}

/// Runs the app's bindings for a key a raw view hears, before the view is
/// notified: the binding whose trigger matches the event best where the
/// shortcut controller would take it (an exact match before a Latin-group
/// layout fallback) and whose window is the key's (its `pass_through`
/// respected). Reports it once (`KeyCommand`) and says what it did; the
/// controller then leaves the whole press alone ([`controller_acts`]), so
/// an older binding of the same keystroke cannot report or consume it
/// either.
pub(crate) fn raw(surface: &Surface, event: &gtk::gdk::Event, repeat: bool) -> RawFire {
    // This path makes the entire shortcut decision, even when a passing
    // binding's repeat reports nothing. The controller must not retry an
    // older match after it.
    surface.keymap.raw_fired.set(true);
    // The root view of the window the key is in.
    let root = event
        .surface()
        .and_then(|s| crate::window::root_at(surface, &s))
        .unwrap_or_else(|| surface.root.clone());
    let (fired, binding) = {
        let triggers = surface.keymap.triggers.borrow();
        pick(
            &triggers[..],
            root.id(),
            repeat,
            |claim| fires(surface, root.upcast_ref(), claim.in_text, claim.yields),
            |trigger| trigger.trigger(event, false),
        )
    };
    let Some(binding) = binding else {
        return fired;
    };
    if let Some(window) = root.root().and_downcast::<gtk::Window>() {
        watch_releases(surface, &window);
    }
    surface.keymap.held.set(Some(binding.id));
    surface.event(
        ROOT_ID,
        EventKind::KeyCommand,
        EventPayload::key_command(binding.id, physical_code(Some(event))),
    );
    fired
}

fn physical_code(event: Option<&gtk::gdk::Event>) -> &'static str {
    event
        .and_then(|event| event.downcast_ref::<gtk::gdk::KeyEvent>())
        .map_or("", |event| crate::keyboard::dom_code(event.keycode()))
}

/// The binding of `claims` (newest first) whose window is `window`, whose
/// trigger `matches` best and that `eligible` fires (`keymap::fires`), and
/// what its `pass_through` does with the key; `repeat` is the auto-repeat
/// of a key whose binding fires once (`KeyMatch`'s rules).
///
/// Match quality wins over newness, as in `gtk::ShortcutController`: a
/// trigger that names the keys of the layout's Latin group (`mod+w` under
/// Hebrew) matches partially, and an eligible exact match outranks every
/// partial one. Within a quality the newest eligible binding is the one, as
/// before.
fn pick(
    claims: &[Claim],
    window: NodeId,
    repeat: bool,
    eligible: impl Fn(&Claim) -> bool,
    matches: impl Fn(&gtk::ShortcutTrigger) -> gtk::gdk::KeyMatch,
) -> (RawFire, Option<KeyBinding>) {
    // The newest partial match, kept until no exact match turns up. One
    // pass, no allocation: the hot path is a key press.
    let mut partial = None;
    let mut exact = None;
    for claim in claims {
        let binding = &claim.binding;
        if !claim.window.is_none_or(|w| w == window) || !eligible(claim) {
            continue;
        }
        match matches(&claim.trigger) {
            gtk::gdk::KeyMatch::Exact => {
                exact = Some(*binding);
                break;
            }
            gtk::gdk::KeyMatch::Partial => {
                partial.get_or_insert(*binding);
            }
            _ => {}
        };
    }
    let Some(binding) = exact.or(partial) else {
        return (RawFire::None, None);
    };
    if repeat && !binding.repeat && binding.pass_through {
        // Its auto-repeat goes on as if there were no binding.
        return (RawFire::None, None);
    }
    if repeat && !binding.repeat {
        // Consumed, reported once already.
        return (RawFire::Consumed, None);
    }
    let fired = if binding.pass_through {
        RawFire::Passed
    } else {
        RawFire::Consumed
    };
    (fired, Some(binding))
}

/// Whether the shortcut controller's action acts on this press at all: not
/// after a raw view's dispatch ran the bindings for it ([`raw`]), whatever
/// binding (`claim`) the controller reaches — the newest eligible one was
/// already chosen, and an older duplicate must not report or consume the
/// key either.
fn controller_acts(state: &KeymapState) -> bool {
    !state.raw_fired.get()
}

/// Whether a binding fires where the focus of the window of root view
/// `root` is: never while it is in another surface, in a text field or
/// hosted widget only when the binding may (`in_text`), on a control
/// Return and Space press not when the binding `gives_way` to it
/// ([`gives_way`]).
fn fires(surface: &Surface, root: &gtk::Widget, in_text: bool, gives_way: bool) -> bool {
    let Some(focus) = root.root().and_then(|r| r.focus()) else {
        return true;
    };
    if !(focus.is_ancestor(root) || &focus == root) {
        return false;
    }
    // A field's text widget, or a hosted widget (a web view).
    let editing = !focus.is::<crate::view::NshView>();
    if gives_way && crate::key_focus::is_control(surface, &focus) {
        return false;
    }
    in_text || !editing
}

/// Whether `binding` gives way to a focused control that its key presses:
/// Return and Space, unless it is the focus' own
/// ([`nsh_core::keymap::Keymap::find_at`]).
fn gives_way(binding: &nsh_core::keymap::KeyBinding) -> bool {
    !binding.for_focus
        && nsh_core::input::presses_focused_control(
            binding.keystroke.key,
            binding.keystroke.modifiers,
        )
}

/// The keyval that `key` types with Shift on the display's layout (`slash`
/// → `question`, `Tab` → `ISO_Left_Tab`), if it differs.
fn shifted(display: &gtk::gdk::Display, key: gtk::gdk::Key) -> Option<gtk::gdk::Key> {
    let keys = display.map_keyval(key)?;
    let base = keys
        .iter()
        .filter(|k| k.level() == 0)
        .min_by_key(|k| k.group())?;
    let (shifted, ..) = display.translate_key(
        base.keycode(),
        gtk::gdk::ModifierType::SHIFT_MASK,
        base.group(),
    )?;
    (shifted != key && shifted != gtk::gdk::Key::VoidSymbol).then_some(shifted)
}

/// The GTK trigger of `keystroke` (`<Control><Shift>p`). A key event
/// carries the keyval Shift typed, and Shift counts as consumed: a shifted
/// key other than a letter (`shift+/`, `mod+shift+=`, `shift+tab`) is
/// matched by the keyval `shifted` gives (`question`, `plus`,
/// `ISO_Left_Tab`), as GTK's own bindings name it.
fn trigger(
    keystroke: &Keystroke,
    shifted: impl Fn(gtk::gdk::Key) -> Option<gtk::gdk::Key>,
) -> Option<String> {
    let m = keystroke.modifiers;
    let mut out = String::new();
    for (on, name) in [
        (m.ctrl, "<Control>"),
        (m.alt, "<Alt>"),
        (m.shift, "<Shift>"),
        (m.cmd, "<Super>"),
    ] {
        if on {
            out.push_str(name);
        }
    }
    let name = match keystroke.key {
        Key::Char(c) if c.is_ascii_alphanumeric() => c.to_string(),
        Key::Char(c) => match c {
            ' ' => "space",
            '-' => "minus",
            '=' => "equal",
            '[' => "bracketleft",
            ']' => "bracketright",
            '\\' => "backslash",
            ';' => "semicolon",
            '\'' => "apostrophe",
            ',' => "comma",
            '.' => "period",
            '/' => "slash",
            '`' => "grave",
            _ => return None,
        }
        .to_owned(),
        Key::Enter => "Return".to_owned(),
        Key::Escape => "Escape".to_owned(),
        Key::Tab => "Tab".to_owned(),
        Key::Backspace => "BackSpace".to_owned(),
        Key::Delete => "Delete".to_owned(),
        Key::Insert => "Insert".to_owned(),
        Key::Up => "Up".to_owned(),
        Key::Down => "Down".to_owned(),
        Key::Left => "Left".to_owned(),
        Key::Right => "Right".to_owned(),
        Key::Home => "Home".to_owned(),
        Key::End => "End".to_owned(),
        Key::PageUp => "Page_Up".to_owned(),
        Key::PageDown => "Page_Down".to_owned(),
        Key::F(n) => format!("F{n}"),
    };
    let letter = matches!(keystroke.key, Key::Char(c) if c.is_ascii_alphabetic());
    let name = match gtk::gdk::Key::from_name(&name) {
        Some(key) if m.shift && !letter => shifted(key)
            .and_then(|k| k.name())
            .map_or(name, |n| n.to_string()),
        _ => name,
    };
    out.push_str(&name);
    Some(out)
}

#[cfg(test)]
mod tests {
    use gtk4 as gtk;
    use nsh_core::{
        ROOT_ID,
        keymap::{KeyBinding, Keystroke, When},
        platform::Os,
    };

    use crate::gtk_test::run;

    /// A Linux keystroke of the bindings.
    fn stroke(stroke: &str) -> Keystroke {
        Keystroke::parse(stroke, Os::Linux).expect("a stroke")
    }

    #[test]
    fn non_latin_letters_can_match_a_focused_control_shortcut() {
        let expected = stroke("ctrl+shift+v");
        use gtk::gdk::{Key as GdkKey, ModifierType as M};
        let state = M::CONTROL_MASK | M::SHIFT_MASK;
        let lookup = |key, code| super::physical_letter(key, code, state);
        assert_eq!(lookup(gtk::gdk::Key::Cyrillic_EM, "KeyV"), Some(expected));
        for (key, code) in [
            (GdkKey::agrave, "KeyZ"),
            (GdkKey::eacute, "KeyW"),
            (GdkKey::egrave, "KeyT"),
            (GdkKey::gbreve, "KeyE"),
        ] {
            assert_eq!(lookup(key, code), None, "{key:?} on {code}");
        }
        assert_eq!(lookup(GdkKey::K, "KeyV"), None);
        assert_eq!(lookup(GdkKey::semicolon, "KeyZ"), None);
        assert_eq!(lookup(GdkKey::comma, "KeyM"), None);
        assert_eq!(lookup(GdkKey::dead_acute, "KeyQ"), None);
        assert_eq!(lookup(GdkKey::cent, "KeyC"), None);
        assert_eq!(
            lookup(GdkKey::Greek_omega, "KeyV"),
            Some(stroke("ctrl+shift+v"))
        );
        assert_eq!(
            lookup(GdkKey::hebrew_he, "KeyV"),
            Some(stroke("ctrl+shift+v"))
        );
        assert_eq!(
            lookup(GdkKey::Arabic_ra, "KeyV"),
            Some(stroke("ctrl+shift+v"))
        );
        assert_eq!(
            super::physical_letter(
                GdkKey::Cyrillic_EM,
                "KeyV",
                state | M::from_bits_retain(1 << 7)
            ),
            None,
        );
        assert_eq!(lookup(gtk::gdk::Key::Cyrillic_EM, ""), None);
        assert_eq!(
            super::physical_letter(gtk::gdk::Key::Cyrillic_EM, "KeyV", state | M::ALT_MASK,),
            None,
        );
    }

    /// The trigger GTK parses for `trigger` (`<Control>w`).
    fn trigger(trigger: &str) -> gtk::ShortcutTrigger {
        gtk::ShortcutTrigger::parse_string(trigger).expect("a trigger")
    }

    /// How each of a test's triggers matches the pressed key: the quality
    /// GTK gives a trigger of that name, `None` for the others.
    fn matches<const N: usize>(
        table: [(&'static str, gtk::gdk::KeyMatch); N],
    ) -> impl Fn(&gtk::ShortcutTrigger) -> gtk::gdk::KeyMatch {
        move |trigger| {
            let name = trigger.to_string();
            table
                .iter()
                .find(|entry| name.as_str() == entry.0)
                .map_or(gtk::gdk::KeyMatch::None, |entry| entry.1)
        }
    }

    /// `(trigger, binding)` pairs as [`super::set`] claims them.
    fn claims(pairs: Vec<(gtk::ShortcutTrigger, KeyBinding)>) -> Vec<super::Claim> {
        pairs
            .into_iter()
            .map(|(trigger, binding)| super::Claim {
                trigger,
                binding,
                in_text: binding.in_text,
                window: binding.window,
                yields: super::gives_way(&binding),
            })
            .collect()
    }

    /// The lookup a raw view runs: the best match quality first (as
    /// `gtk::ShortcutController` picks), then the newest of the window's,
    /// `pass_through` respected, and a held key's auto-repeat once.
    #[test]
    fn pick_prefers_exact_over_newer_partial() {
        run(|| {
            // US plus Hebrew: with Hebrew active the physical US `w` types
            // `'`, so `mod+w` is only the layout's Latin-group fallback
            // while `mod+'` is the key the layout really names.
            let triggers = claims(vec![
                (
                    trigger("<Control>w"),
                    KeyBinding::new(1, stroke("mod+w"), When::Always, false),
                ),
                (
                    trigger("<Control>apostrophe"),
                    KeyBinding::new(2, stroke("mod+'"), When::Always, false),
                ),
            ]);
            let both = matches([
                ("<Control>w", gtk::gdk::KeyMatch::Partial),
                ("<Control>apostrophe", gtk::gdk::KeyMatch::Exact),
            ]);
            let (fired, binding) = super::pick(&triggers, ROOT_ID, false, |_| true, both);
            assert_eq!(fired, super::RawFire::Consumed);
            assert_eq!(
                binding.map(|binding| binding.id),
                Some(2),
                "the exact match, not the newer partial one"
            );
            // Only the Latin-group fallback matches: it fires.
            let partial = matches([("<Control>w", gtk::gdk::KeyMatch::Partial)]);
            let (fired, binding) = super::pick(&triggers, ROOT_ID, false, |_| true, &partial);
            assert_eq!(fired, super::RawFire::Consumed);
            assert_eq!(binding.map(|binding| binding.id), Some(1));
            // Nothing matches: nothing is reported.
            let (fired, binding) = super::pick(
                &triggers,
                ROOT_ID,
                false,
                |_| true,
                |_| gtk::gdk::KeyMatch::None,
            );
            assert_eq!(fired, super::RawFire::None);
            assert!(binding.is_none());
        });
    }

    /// A window's own bindings only: another window's exact match is not
    /// this window's, and an ineligible binding never shadows an eligible
    /// partial one.
    #[test]
    fn pick_respects_windows_before_match_quality() {
        run(|| {
            let triggers = claims(vec![
                (
                    trigger("<Control>a"),
                    KeyBinding::new(1, stroke("mod+a"), When::Always, false).in_window(7),
                ),
                (
                    trigger("<Control>b"),
                    KeyBinding::new(2, stroke("mod+b"), When::Always, false)
                        .in_window(ROOT_ID)
                        .passing_through(true),
                ),
            ]);
            let quality = matches([
                ("<Control>a", gtk::gdk::KeyMatch::Exact),
                ("<Control>b", gtk::gdk::KeyMatch::Partial),
            ]);
            // The main window only has the passing partial fallback.
            let (fired, binding) = super::pick(&triggers, ROOT_ID, false, |_| true, &quality);
            assert_eq!(fired, super::RawFire::Passed);
            assert_eq!(binding.map(|binding| binding.id), Some(2));
            // Window 7's exact binding takes the key.
            let (fired, binding) = super::pick(&triggers, 7, false, |_| true, &quality);
            assert_eq!(fired, super::RawFire::Consumed);
            assert_eq!(binding.map(|binding| binding.id), Some(1));
            // A window with neither hears nothing.
            let (fired, binding) = super::pick(&triggers, 9, false, |_| true, &quality);
            assert_eq!(fired, super::RawFire::None);
            assert!(binding.is_none());
        });
    }

    /// An ineligible binding never shadows an eligible one: the raw view
    /// rules (`keymap::fires`: a text field, a control's Return or Space)
    /// choose before match quality does.
    #[test]
    fn pick_skips_ineligible_bindings() {
        run(|| {
            let triggers = claims(vec![
                (
                    trigger("<Control>a"),
                    KeyBinding::new(1, stroke("mod+a"), When::Always, false),
                ),
                (
                    trigger("<Control>a"),
                    KeyBinding::new(2, stroke("mod+a"), When::Always, false).passing_through(true),
                ),
            ]);
            let exact = matches([("<Control>a", gtk::gdk::KeyMatch::Exact)]);
            // The newest binding does not fire here: the older one is the
            // press's.
            let (fired, binding) = super::pick(
                &triggers,
                ROOT_ID,
                false,
                |claim| claim.binding.id == 1,
                &exact,
            );
            assert_eq!(fired, super::RawFire::Consumed);
            assert_eq!(binding.map(|binding| binding.id), Some(1));
            // None eligible: no binding takes the key at all.
            let (fired, binding) = super::pick(&triggers, ROOT_ID, false, |_| false, &exact);
            assert_eq!(fired, super::RawFire::None);
            assert!(binding.is_none());
        });
    }

    #[test]
    fn pick_respects_repeats_and_pass_through_within_a_match_quality() {
        run(|| {
            // A repeat of an exact binding that fires once: consumed,
            // reported once already.
            let once = claims(vec![(
                trigger("<Control>a"),
                KeyBinding::new(1, stroke("mod+a"), When::Always, false),
            )]);
            let exact = matches([("<Control>a", gtk::gdk::KeyMatch::Exact)]);
            let (fired, binding) = super::pick(&once, ROOT_ID, true, |_| true, &exact);
            assert_eq!(fired, super::RawFire::Consumed);
            assert!(binding.is_none());

            // A passing binding lets its auto-repeat go on as if it were
            // not there, partial or exact.
            let passing = claims(vec![(
                trigger("<Control>b"),
                KeyBinding::new(2, stroke("mod+b"), When::Always, false).passing_through(true),
            )]);
            let partial = matches([("<Control>b", gtk::gdk::KeyMatch::Partial)]);
            let (fired, binding) = super::pick(&passing, ROOT_ID, true, |_| true, &partial);
            assert_eq!(fired, super::RawFire::None);
            assert!(binding.is_none());
            // Its press reports and passes the key on.
            let (fired, binding) = super::pick(&passing, ROOT_ID, false, |_| true, &partial);
            assert_eq!(fired, super::RawFire::Passed);
            assert_eq!(binding.map(|binding| binding.id), Some(2));

            // A binding that repeats keeps reporting on the repeats.
            let repeating = claims(vec![(
                trigger("<Control>c"),
                KeyBinding::new(3, stroke("mod+c"), When::Always, true),
            )]);
            let exact = matches([("<Control>c", gtk::gdk::KeyMatch::Exact)]);
            let (fired, binding) = super::pick(&repeating, ROOT_ID, true, |_| true, &exact);
            assert_eq!(fired, super::RawFire::Consumed);
            assert_eq!(binding.map(|binding| binding.id), Some(3));

            // The newest of two equal matches decides, so an older duplicate
            // (which the guard keeps the controller from acting on) never
            // takes the key.
            let duplicates = claims(vec![
                (
                    trigger("<Control>a"),
                    KeyBinding::new(4, stroke("mod+a"), When::Always, false).passing_through(true),
                ),
                (
                    trigger("<Control>a"),
                    KeyBinding::new(5, stroke("mod+a"), When::Always, false),
                ),
            ]);
            let exact = matches([("<Control>a", gtk::gdk::KeyMatch::Exact)]);
            let (fired, binding) = super::pick(&duplicates, ROOT_ID, false, |_| true, &exact);
            assert_eq!(fired, super::RawFire::Passed, "the newest passes it on");
            assert_eq!(binding.map(|binding| binding.id), Some(4));
        });
    }

    #[test]
    fn triggers() {
        use gtk4::gdk::Key;
        // The US layout's shifted keys.
        let us = |key| match key {
            Key::slash => Some(Key::question),
            Key::equal => Some(Key::plus),
            Key::_1 => Some(Key::exclam),
            Key::Tab => Some(Key::ISO_Left_Tab),
            _ => None,
        };
        let t = |s| super::trigger(&Keystroke::parse(s, Os::Linux).unwrap(), us).unwrap();
        assert_eq!(t("mod+shift+p"), "<Control><Shift>p");
        assert_eq!(t("alt+enter"), "<Alt>Return");
        assert_eq!(t("cmd+["), "<Super>bracketleft");
        assert_eq!(t("f5"), "F5");
        assert_eq!(t("shift+/"), "<Shift>question");
        assert_eq!(t("mod+shift+="), "<Control><Shift>plus");
        assert_eq!(t("mod+shift+1"), "<Control><Shift>exclam");
        assert_eq!(t("shift+tab"), "<Shift>ISO_Left_Tab");
        assert_eq!(t("mod+="), "<Control>equal");
    }
}
